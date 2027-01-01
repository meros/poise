//! Windows and menus as the copy of Smithay still speaks them, in the words of `poise-wayland`.
//!
//! It goes when `poise-wayland` speaks them itself (#285). The rest of the backend sees only surface
//! numbers and plain values, and calls by the names that the commands will have there.

use std::collections::{BTreeMap, HashMap};

use poise_types::SurfaceId;
use poise_wayland::{
    Adjust, Answers, ClientHost as _, ClientId, Place, PopupEvent, Positioner, Serial, Side, Sides,
    TitleBar, TitleBarWish, ToplevelAct, ToplevelEvent, ToplevelState, ToplevelWish,
};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_popup::XdgPopup;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_positioner::{
    Anchor, ConstraintAdjustment, Gravity,
};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::{
    ResizeEdge, State, WmCapabilities, XdgToplevel,
};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::{Logical, Rectangle, SERIAL_COUNTER, Size};
use smithay::wayland::compositor::{Cacheable, with_states};
use smithay::wayland::shell::xdg::decoration::{XdgDecorationHandler, XdgDecorationState};
use smithay::wayland::shell::xdg::dialog::{XdgDialogHandler, XdgDialogState};
use smithay::wayland::shell::xdg::{
    self as copy, Configure, PopupSurface, PositionerState, ShellClient, SurfaceCachedState,
    ToplevelSurface, XdgPopupSurfaceData, XdgShellHandler, XdgShellState, XdgToplevelSurfaceData,
};
use smithay::{delegate_xdg_decoration, delegate_xdg_dialog, delegate_xdg_shell};

use crate::state::PoiseState;

/// The windows and menus of the copy.
#[derive(Debug)]
pub(crate) struct ShellCopy {
    shell: XdgShellState,
    _decoration: XdgDecorationState,
    _dialog: XdgDialogState,
    toplevels: BTreeMap<SurfaceId, ToplevelSurface>,
    popups: BTreeMap<SurfaceId, PopupSurface>,
    /// Who was asked whether they are still there, and by what.
    pings: HashMap<ClientId, ShellClient>,
}

/// The configure that was acked before a commit. It takes effect with that commit, which may wait
/// for the GPU while the client acks the next one.
#[derive(Debug, Default)]
struct Acked(Option<Serial>);

impl Cacheable for Acked {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        Self(self.0.take())
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        if self.0.is_some() {
            *into = self;
        }
    }
}

/// Windows.
impl ShellCopy {
    pub(crate) fn new(display: &DisplayHandle) -> Self {
        Self {
            shell: XdgShellState::new_with_capabilities::<PoiseState>(
                display,
                // As sway: clients need not offer maximize, minimize or a window menu. The plan adds
                // the first two for the windows that can be.
                [WmCapabilities::Fullscreen],
            ),
            _decoration: XdgDecorationState::new::<PoiseState>(display),
            _dialog: XdgDialogState::new::<PoiseState>(display),
            toplevels: BTreeMap::new(),
            popups: BTreeMap::new(),
            pings: HashMap::new(),
        }
    }

    /// Whether the app of the window `surface` was told something already.
    pub(crate) fn toplevel_started(&self, surface: SurfaceId) -> bool {
        let toplevel = self.toplevels.get(&surface);
        toplevel.is_some_and(ToplevelSurface::is_initial_configure_sent)
    }

    /// What the app of the window `surface` is told next.
    pub(crate) fn planned(&self, surface: SurfaceId) -> Option<ToplevelState> {
        let toplevel = self.toplevels.get(&surface)?;
        Some(toplevel.with_pending_state(|state| plain(state)))
    }

    /// Change what the app of the window `surface` is told next. Returns whether that is anything
    /// else than it was going to be.
    pub(crate) fn plan_toplevel(
        &mut self,
        surface: SurfaceId,
        change: impl FnOnce(&mut ToplevelState),
    ) -> bool {
        let Some(toplevel) = self.toplevels.get(&surface) else {
            return false;
        };
        toplevel.with_pending_state(|state| {
            let before = plain(state);
            let mut after = before;
            change(&mut after);
            put(state, &after);
            before != after
        })
    }

    /// Whether the app of the window `surface` has not heard yet what is planned for it.
    pub(crate) fn toplevel_has_news(&self, surface: SurfaceId) -> bool {
        let toplevel = self.toplevels.get(&surface);
        toplevel.is_some_and(ToplevelSurface::has_pending_changes)
    }

    /// Tell the app of the window `surface` what is planned for it, also if it knows.
    pub(crate) fn configure_toplevel(&mut self, surface: SurfaceId) -> Option<Serial> {
        let serial = self.toplevels.get(&surface)?.send_configure();
        Serial::new(serial.into())
    }

    /// The same, if it does not know.
    pub(crate) fn tell_toplevel(&mut self, surface: SurfaceId) -> Option<Serial> {
        let serial = self.toplevels.get(&surface)?.send_pending_configure()?;
        Serial::new(serial.into())
    }

    /// The window `surface` shows nothing any more, and begins anew.
    pub(crate) fn restart_toplevel(&mut self, surface: SurfaceId) {
        if let Some(toplevel) = self.toplevels.get(&surface) {
            toplevel.reset_initial_configure_sent();
        }
    }

    /// Ask the app of the window `surface` to close it.
    pub(crate) fn close_toplevel(&self, surface: SurfaceId) {
        if let Some(toplevel) = self.toplevels.get(&surface) {
            toplevel.send_close();
        }
    }

    pub(crate) fn answers(&self, surface: SurfaceId) -> Option<Answers> {
        let toplevel = self.toplevels.get(&surface)?;
        with_states(toplevel.wl_surface(), |states| {
            let role = states.data_map.get::<XdgToplevelSurfaceData>()?;
            let role = role.lock().ok()?;
            let pending = role.pending_configures().last().map(|c| &c.state);
            let size = |s: Option<Size<i32, _>>| s.map_or((0, 0), |s| (s.w, s.h));
            Some(Answers {
                latest: size(pending.or(role.last_acked.as_ref())?.size),
                answered: size(role.current.size),
                all: pending.is_none() && role.current_serial == role.configure_serial,
            })
        })
    }

    /// What the commits of the window `surface` since the last call answer, if anything.
    pub(crate) fn take_answered(&mut self, surface: SurfaceId) -> Option<Serial> {
        let toplevel = self.toplevels.get(&surface)?;
        with_states(toplevel.wl_surface(), |states| {
            states.cached_state.get::<Acked>().current().0.take()
        })
    }

    /// Ask the app of the window `surface` whether it is still there. Returns whether that went out.
    /// The answer is [`ToplevelEvent::Ponged`].
    pub(crate) fn ping(&mut self, surface: SurfaceId) -> bool {
        self.pings.retain(|_, shell| shell.alive());
        let Some(toplevel) = self.toplevels.get(&surface) else {
            return false;
        };
        let Some(client) = toplevel.wl_surface().client() else {
            return false;
        };
        let shell = toplevel.client();
        let sent = shell.send_ping(SERIAL_COUNTER.next_serial()).is_ok();
        if sent {
            self.pings.insert(client.id(), shell);
        }
        sent
    }

    /// Whether `client` can still answer a ping.
    pub(crate) fn can_pong(&self, client: &ClientId) -> bool {
        self.pings.get(client).is_some_and(ShellClient::alive)
    }

    /// The part of `surface`, a window or a menu, that its app says is it. As of its last commit.
    pub(crate) fn window_geometry(&self, surface: SurfaceId) -> Option<Place> {
        let toplevel = self
            .toplevels
            .get(&surface)
            .map(ToplevelSurface::wl_surface);
        let object =
            toplevel.or_else(|| self.popups.get(&surface).map(PopupSurface::wl_surface))?;
        with_states(object, |states| {
            let mut cached = states.cached_state.get::<SurfaceCachedState>();
            cached.current().geometry.map(place_of)
        })
    }

    /// The object of a toplevel drag until that is in `poise-wayland` (#287).
    pub(crate) fn toplevel_of(&self, object: &XdgToplevel) -> Option<WlSurface> {
        Some(self.shell.get_toplevel(object)?.wl_surface().clone())
    }

    fn toplevel_id(&self, toplevel: &ToplevelSurface) -> Option<SurfaceId> {
        let mut all = self.toplevels.iter();
        all.find(|(_, t)| *t == toplevel).map(|(id, _)| *id)
    }
}

/// Menus.
impl ShellCopy {
    pub(crate) fn popup_rules(&self, surface: SurfaceId) -> Option<Positioner> {
        let popup = self.popups.get(&surface)?;
        Some(popup.with_pending_state(|state| rules_of(&state.positioner)))
    }

    /// Where the menu `surface` is or is going to be, in the window geometry of its parent.
    pub(crate) fn popup_place(&self, surface: SurfaceId) -> Option<Place> {
        let popup = self.popups.get(&surface)?;
        Some(popup.with_pending_state(|state| place_of(state.geometry)))
    }

    /// The menu `surface` goes there. Its app hears that with the next answer.
    pub(crate) fn place_popup(&mut self, surface: SurfaceId, place: Place) {
        if let Some(popup) = self.popups.get(&surface) {
            popup.with_pending_state(|state| state.geometry = rectangle_of(place));
        }
    }

    /// Tell the app of the menu `surface` its place. `false`: it cannot hear of another one, or
    /// has yet to take the rules that ask for this.
    pub(crate) fn configure_popup(&mut self, surface: SurfaceId) -> bool {
        let popup = self.popups.get(&surface);
        popup.is_some_and(|p| p.send_configure().is_ok())
    }

    /// The same, as the answer to [`PopupEvent::Moved`].
    pub(crate) fn answer_moved_popup(&mut self, surface: SurfaceId, token: u32) {
        if let Some(popup) = self.popups.get(&surface) {
            popup.send_repositioned(token);
        }
    }

    /// Tell the app of the menu `surface` that the user is done with it.
    pub(crate) fn dismiss_popup(&self, surface: SurfaceId) {
        if let Some(popup) = self.popups.get(&surface) {
            popup.send_popup_done();
        }
    }

    /// The panel `parent` says that `popup` is its own. Returns which menu that is, unless it has a
    /// parent already.
    pub(crate) fn give_parent(
        &mut self,
        popup: &XdgPopup,
        parent: &WlSurface,
    ) -> Option<SurfaceId> {
        let popup = self.shell.get_popup(popup)?;
        if popup.get_parent_surface().is_some() {
            // The protocol requires a null parent; keep the one the client gave.
            return None;
        }
        with_states(popup.wl_surface(), |states| {
            if let Some(data) = states.data_map.get::<XdgPopupSurfaceData>() {
                data.lock().expect("popup data lock").parent = Some(parent.clone());
            }
        });
        self.popup_id(&popup)
    }

    fn popup_id(&self, popup: &PopupSurface) -> Option<SurfaceId> {
        let mut all = self.popups.iter();
        all.find(|(_, p)| *p == popup).map(|(id, _)| *id)
    }
}

impl PoiseState {
    /// What the app of the window `surface` says of it.
    pub(crate) fn toplevel_wish(&self, surface: SurfaceId) -> Option<ToplevelWish> {
        let toplevel = self.xdg.toplevels.get(&surface)?;
        let parent = toplevel.parent().and_then(|p| self.clients.surfaces.id(&p));
        with_states(toplevel.wl_surface(), |states| {
            let role = states.data_map.get::<XdgToplevelSurfaceData>()?;
            let role = role.lock().ok()?;
            let mut cached = states.cached_state.get::<SurfaceCachedState>();
            let current = cached.current();
            Some(ToplevelWish {
                title: role.title.clone(),
                app_id: role.app_id.clone(),
                parent,
                min_size: (current.min_size.w, current.min_size.h),
                max_size: (current.max_size.w, current.max_size.h),
                geometry: current.geometry.map(place_of),
            })
        })
    }

    fn pass_on(&mut self, toplevel: &ToplevelSurface, act: ToplevelAct) {
        if let Some(surface) = self.xdg.toplevel_id(toplevel) {
            self.client_event(ToplevelEvent::Did { surface, act }.into());
        }
    }
}

impl XdgShellHandler for PoiseState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg.shell
    }

    fn new_toplevel(&mut self, toplevel: ToplevelSurface) {
        let surface = self.clients.surfaces.name(toplevel.wl_surface());
        self.xdg.toplevels.insert(surface, toplevel);
        self.client_event(ToplevelEvent::Opened { surface }.into());
    }

    fn toplevel_destroyed(&mut self, toplevel: ToplevelSurface) {
        if let Some(surface) = self.xdg.toplevel_id(&toplevel) {
            self.client_event(ToplevelEvent::Closed { surface }.into());
            self.xdg.toplevels.remove(&surface);
        }
    }

    fn title_changed(&mut self, toplevel: ToplevelSurface) {
        self.pass_on(&toplevel, ToplevelAct::Title);
    }

    fn parent_changed(&mut self, toplevel: ToplevelSurface) {
        self.pass_on(&toplevel, ToplevelAct::Parent);
    }

    fn fullscreen_request(&mut self, toplevel: ToplevelSurface, output: Option<WlOutput>) {
        let screen = output.and_then(|o| self.clients.screen(&o));
        self.pass_on(&toplevel, ToplevelAct::Fullscreen { on: true, screen });
    }

    fn unfullscreen_request(&mut self, toplevel: ToplevelSurface) {
        let act = ToplevelAct::Fullscreen {
            on: false,
            screen: None,
        };
        self.pass_on(&toplevel, act);
    }

    fn maximize_request(&mut self, toplevel: ToplevelSurface) {
        self.pass_on(&toplevel, ToplevelAct::Maximise(true));
    }

    fn unmaximize_request(&mut self, toplevel: ToplevelSurface) {
        self.pass_on(&toplevel, ToplevelAct::Maximise(false));
    }

    fn minimize_request(&mut self, toplevel: ToplevelSurface) {
        self.pass_on(&toplevel, ToplevelAct::Minimise);
    }

    fn move_request(&mut self, toplevel: ToplevelSurface, _: WlSeat, _: smithay::utils::Serial) {
        self.pass_on(&toplevel, ToplevelAct::Move);
    }

    fn resize_request(
        &mut self,
        toplevel: ToplevelSurface,
        _: WlSeat,
        _: smithay::utils::Serial,
        edges: ResizeEdge,
    ) {
        if let Some(sides) = sides_of(edges) {
            self.pass_on(&toplevel, ToplevelAct::Resize(sides));
        }
    }

    fn ack_configure(&mut self, object: WlSurface, configure: Configure) {
        if let Configure::Toplevel(c) = configure
            && let Some(serial) = Serial::new(c.serial.into())
            && let Some(surface) = self.clients.surfaces.id(&object)
        {
            with_states(&object, |states| {
                states.cached_state.get::<Acked>().pending().0 = Some(serial);
            });
            let act = ToplevelAct::Answered(serial);
            self.client_event(ToplevelEvent::Did { surface, act }.into());
        }
    }

    fn client_pong(&mut self, shell: ShellClient) {
        let mut pings = self.xdg.pings.iter();
        let client = pings.find(|(_, s)| **s == shell).map(|(id, _)| id.clone());
        if let Some(client) = client {
            self.xdg.pings.remove(&client);
            self.client_event(ToplevelEvent::Ponged { client }.into());
        }
    }

    fn new_popup(&mut self, popup: PopupSurface, positioner: PositionerState) {
        let surface = self.clients.surfaces.name(popup.wl_surface());
        let parent = popup.get_parent_surface();
        let parent = parent.map(|p| self.clients.surfaces.name(&p));
        self.xdg.popups.insert(surface, popup);
        let rules = rules_of(&positioner);
        let event = PopupEvent::Opened {
            surface,
            parent,
            rules,
        };
        self.client_event(event.into());
    }

    fn grab(&mut self, popup: PopupSurface, _: WlSeat, _: smithay::utils::Serial) {
        if let Some(surface) = self.xdg.popup_id(&popup) {
            self.client_event(PopupEvent::Grabbed { surface }.into());
        }
    }

    fn reposition_request(&mut self, popup: PopupSurface, positioner: PositionerState, token: u32) {
        if let Some(surface) = self.xdg.popup_id(&popup) {
            popup.with_pending_state(|state| state.positioner = positioner);
            let rules = rules_of(&positioner);
            let event = PopupEvent::Moved {
                surface,
                rules,
                token,
            };
            self.client_event(event.into());
        }
    }

    fn popup_destroyed(&mut self, popup: PopupSurface) {
        if let Some(surface) = self.xdg.popup_id(&popup) {
            self.client_event(PopupEvent::Closed { surface }.into());
            self.xdg.popups.remove(&surface);
        }
    }
}

impl XdgDecorationHandler for PoiseState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        self.pass_on(&toplevel, ToplevelAct::TitleBar(TitleBarWish::Open));
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: Mode) {
        let who = match mode {
            Mode::ClientSide => TitleBar::App,
            _ => TitleBar::Host,
        };
        self.pass_on(&toplevel, ToplevelAct::TitleBar(TitleBarWish::Drawn(who)));
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.pass_on(&toplevel, ToplevelAct::TitleBar(TitleBarWish::Open));
    }
}

impl XdgDialogHandler for PoiseState {
    fn modal_changed(&mut self, toplevel: ToplevelSurface, modal: bool) {
        self.pass_on(&toplevel, ToplevelAct::Modal(modal));
    }
}

delegate_xdg_shell!(PoiseState);
delegate_xdg_decoration!(PoiseState);
delegate_xdg_dialog!(PoiseState);

/// A state of a window that is on or off.
type Flag = fn(&mut ToplevelState) -> &mut bool;

/// The states of the copy and where they are in a [`ToplevelState`], in the order in which apps are
/// told them.
const STATES: [(State, Flag); 9] = [
    (State::Fullscreen, |s| &mut s.fullscreen),
    (State::Maximized, |s| &mut s.maximised),
    (State::TiledLeft, |s| &mut s.tiled.left),
    (State::TiledRight, |s| &mut s.tiled.right),
    (State::TiledTop, |s| &mut s.tiled.top),
    (State::TiledBottom, |s| &mut s.tiled.bottom),
    (State::Activated, |s| &mut s.activated),
    (State::Resizing, |s| &mut s.resizing),
    (State::Suspended, |s| &mut s.suspended),
];

fn plain(state: &copy::ToplevelState) -> ToplevelState {
    let mut plain = ToplevelState {
        size: state.size.map(|s| (s.w, s.h)),
        can_maximise: state.capabilities.contains(WmCapabilities::Maximize),
        can_minimise: state.capabilities.contains(WmCapabilities::Minimize),
        title_bar: state.decoration_mode.map(|mode| match mode {
            Mode::ClientSide => TitleBar::App,
            _ => TitleBar::Host,
        }),
        ..ToplevelState::default()
    };
    for (which, field) in STATES {
        *field(&mut plain) = state.states.contains(which);
    }
    plain
}

fn put(state: &mut copy::ToplevelState, plain: &ToplevelState) {
    state.size = plain.size.map(Size::from);
    let mut plain = *plain;
    for (which, field) in STATES {
        if *field(&mut plain) {
            state.states.set(which);
        } else {
            state.states.unset(which);
        }
    }
    for (which, can) in [
        (WmCapabilities::Maximize, plain.can_maximise),
        (WmCapabilities::Minimize, plain.can_minimise),
    ] {
        if can {
            state.capabilities.set(which);
        } else {
            state.capabilities.unset(which);
        }
    }
    state.decoration_mode = plain.title_bar.map(|who| match who {
        TitleBar::App => Mode::ClientSide,
        TitleBar::Host => Mode::ServerSide,
    });
}

const fn sides_of(edge: ResizeEdge) -> Option<Sides> {
    let (left, right, top, bottom) = match edge {
        ResizeEdge::Top => (false, false, true, false),
        ResizeEdge::Bottom => (false, false, false, true),
        ResizeEdge::Left => (true, false, false, false),
        ResizeEdge::Right => (false, true, false, false),
        ResizeEdge::TopLeft => (true, false, true, false),
        ResizeEdge::BottomLeft => (true, false, false, true),
        ResizeEdge::TopRight => (false, true, true, false),
        ResizeEdge::BottomRight => (false, true, false, true),
        _ => return None,
    };
    Some(Sides {
        left,
        right,
        top,
        bottom,
    })
}

fn rules_of(p: &PositionerState) -> Positioner {
    let anchor = match p.anchor_edges {
        Anchor::Top => (Side::Middle, Side::Start),
        Anchor::Bottom => (Side::Middle, Side::End),
        Anchor::Left => (Side::Start, Side::Middle),
        Anchor::Right => (Side::End, Side::Middle),
        Anchor::TopLeft => (Side::Start, Side::Start),
        Anchor::BottomLeft => (Side::Start, Side::End),
        Anchor::TopRight => (Side::End, Side::Start),
        Anchor::BottomRight => (Side::End, Side::End),
        _ => (Side::Middle, Side::Middle),
    };
    let gravity = match p.gravity {
        Gravity::Top => (Side::Middle, Side::Start),
        Gravity::Bottom => (Side::Middle, Side::End),
        Gravity::Left => (Side::Start, Side::Middle),
        Gravity::Right => (Side::End, Side::Middle),
        Gravity::TopLeft => (Side::Start, Side::Start),
        Gravity::BottomLeft => (Side::Start, Side::End),
        Gravity::TopRight => (Side::End, Side::Start),
        Gravity::BottomRight => (Side::End, Side::End),
        _ => (Side::Middle, Side::Middle),
    };
    let may = |flip, slide, resize| Adjust {
        flip: p.constraint_adjustment.contains(flip),
        slide: p.constraint_adjustment.contains(slide),
        resize: p.constraint_adjustment.contains(resize),
    };
    Positioner {
        size: (p.rect_size.w, p.rect_size.h),
        anchor_rect: place_of(p.anchor_rect),
        anchor,
        gravity,
        offset: (p.offset.x, p.offset.y),
        adjust: (
            may(
                ConstraintAdjustment::FlipX,
                ConstraintAdjustment::SlideX,
                ConstraintAdjustment::ResizeX,
            ),
            may(
                ConstraintAdjustment::FlipY,
                ConstraintAdjustment::SlideY,
                ConstraintAdjustment::ResizeY,
            ),
        ),
        reactive: p.reactive,
    }
}

fn place_of(r: Rectangle<i32, Logical>) -> Place {
    Place {
        x: r.loc.x,
        y: r.loc.y,
        w: r.size.w,
        h: r.size.h,
    }
}

fn rectangle_of(p: Place) -> Rectangle<i32, Logical> {
    Rectangle::new((p.x, p.y).into(), (p.w, p.h).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A popup goes where the copy of Smithay put it, for all rules there are. Until it leaves (#285).
    #[test]
    fn a_popup_goes_where_it_went() {
        let anchors = [
            Anchor::None,
            Anchor::Top,
            Anchor::Bottom,
            Anchor::Left,
            Anchor::Right,
            Anchor::TopLeft,
            Anchor::BottomLeft,
            Anchor::TopRight,
            Anchor::BottomRight,
        ];
        let gravities = [
            Gravity::None,
            Gravity::Top,
            Gravity::Bottom,
            Gravity::Left,
            Gravity::Right,
            Gravity::TopLeft,
            Gravity::BottomLeft,
            Gravity::TopRight,
            Gravity::BottomRight,
        ];
        let bounds = Rectangle::new((-3, 5).into(), (101, 83).into());
        let mut outside = 0;
        for anchor_edges in anchors {
            for gravity in gravities {
                for adjust in 0..64 {
                    for at in [-200, -40, -3, 7, 40, 90, 300] {
                        for size in [1, 33, 90, 150] {
                            let p = PositionerState {
                                rect_size: (size, size + 2).into(),
                                anchor_rect: Rectangle::new(
                                    (at, 60 - at).into(),
                                    (15, size / 2).into(),
                                ),
                                anchor_edges,
                                gravity,
                                constraint_adjustment: ConstraintAdjustment::from_bits_truncate(
                                    adjust,
                                ),
                                offset: (at / 9, -3).into(),
                                ..PositionerState::default()
                            };
                            let rules = rules_of(&p);
                            assert_eq!(rules.place(), place_of(p.get_geometry()));
                            let was = p.get_unconstrained_geometry(bounds);
                            outside += usize::from(was != p.get_geometry());
                            let now = rules.place_in(place_of(bounds));
                            assert_eq!(now, place_of(was), "{p:?}");
                        }
                    }
                }
            }
        }
        assert!(outside > 10_000, "it has to matter: {outside}");
    }
}
