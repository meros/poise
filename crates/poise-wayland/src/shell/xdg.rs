//! `xdg_wm_base` and `xdg_surface`: what windows and menus have in common.
//!
//! An `xdg_surface` is only the way from a surface to its role. What is kept is in the record of the
//! surface, as a [`Toplevel`] or a [`Popup`].

use std::collections::HashMap;

use poise_types::SurfaceId;
use smithay::wayland::compositor::{get_role, give_role};
use wayland_server::backend::{ClientId, ObjectId};
use wayland_server::{DataInit, Resource, WEnum};

use super::popup::Popup;
use super::toplevel::Toplevel;
use super::wire;
use super::{Place, Positioner, Side};
use crate::dispatch::{Call, Global, Host, Interface, OfSurface, Plain};
use crate::{ClientEvent, Clients, PopupEvent, Serial, ToplevelEvent};

/// The name of the role in the copy, which has the roles until #292.
const TOPLEVEL: &str = "xdg_toplevel";
const POPUP: &str = "xdg_popup";

/// The data of an `xdg_surface`.
#[derive(Debug)]
pub struct OfXdgSurface {
    /// It may be gone before it.
    surface: SurfaceId,
    /// What made it, which hears of most mistakes.
    shell: wire::XdgWmBase,
}

#[derive(Debug, Default)]
pub(crate) struct Shells {
    /// By their `xdg_wm_base`.
    all: HashMap<ObjectId, Shell>,
    positioners: HashMap<ObjectId, Positioner>,
}

#[derive(Debug)]
struct Shell {
    object: wire::XdgWmBase,
    client: Option<ClientId>,
    /// How many `xdg_surface`s it made that are still there.
    surfaces: usize,
    /// It was asked whether its app is still there, and has not answered.
    asked: Option<Serial>,
}

/// The part of [`Said`](crate::Said) that is a window's or a menu's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ShellSaid {
    /// Without shadows.
    pub(super) geometry: Option<Place>,
    pub(super) min_size: (i32, i32),
    pub(super) max_size: (i32, i32),
    /// The last configure that was answered.
    pub(super) acked: Option<Serial>,
}

impl<H> Clients<H> {
    /// A commit of `surface` counts now. For windows and menus. Until #292, where the commits come
    /// here too.
    pub fn shell_committed(&mut self, surface: SurfaceId) {
        let Some(said) = self.said(surface, |said| said.shell) else {
            return;
        };
        let Some(kept) = self.surfaces.kept(surface) else {
            return;
        };
        if let Some(toplevel) = &mut kept.toplevel {
            toplevel.committed(said);
        }
        if let Some(popup) = &mut kept.popup {
            popup.committed(said);
        }
    }

    /// The window or menu `surface` shows nothing any more. It begins anew, with a first configure.
    pub fn restart(&mut self, surface: SurfaceId) {
        let Some(kept) = self.surfaces.kept(surface) else {
            return;
        };
        if let Some(toplevel) = &mut kept.toplevel {
            toplevel.restart();
        }
        if let Some(popup) = &mut kept.popup {
            popup.places.start_over();
        }
    }

    /// The part of `surface`, a window or a menu, that its app says is it. As of its last commit.
    #[must_use]
    pub fn window_geometry(&self, surface: SurfaceId) -> Option<Place> {
        let kept = self.surfaces.look(surface)?;
        let window = kept.toplevel.as_ref().map(|t| t.said.geometry);
        window.or_else(|| Some(kept.popup.as_ref()?.said.geometry))?
    }

    /// Ask the app of the window `surface` whether it is still there. Returns whether that went out:
    /// an app that has yet to answer is not asked again. The answer is [`ToplevelEvent::Ponged`].
    pub fn ping(&mut self, surface: SurfaceId) -> bool {
        let toplevel = self.surfaces.look(surface);
        let shell = toplevel
            .and_then(|kept| kept.toplevel.as_ref()?.xdg.own_data())
            .and_then(|of| self.shells.all.get_mut(&of.shell.id()));
        let Some(shell) = shell.filter(|shell| shell.asked.is_none()) else {
            return false;
        };
        let serial = Serial::next();
        shell.asked = Some(serial);
        shell.object.ping(serial.raw());
        true
    }

    /// Whether `client` was asked and can still answer.
    #[must_use]
    pub fn can_pong(&self, client: &ClientId) -> bool {
        let mut all = self.shells.all.values();
        all.any(|shell| shell.asked.is_some() && shell.client.as_ref() == Some(client))
    }
}

impl Global for wire::XdgWmBase {
    const VERSION: u32 = 6;

    fn bound<H: Host>(clients: &mut Clients<H>, object: &Self) {
        let shell = Shell {
            object: object.clone(),
            client: object.client().map(|c| c.id()),
            surfaces: 0,
            asked: None,
        };
        clients.shells.all.insert(object.id(), shell);
    }
}

impl Interface for wire::XdgWmBase {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::xdg_wm_base::{Error, Request};
        let shells = &mut call.clients.shells;
        let shell = shells.all.get_mut(&call.object.id())?;
        match request {
            Request::CreatePositioner { id } => {
                let positioner = H::init(new, id, ());
                let rules = Positioner::default();
                shells.positioners.insert(positioner.id(), rules);
            }
            Request::GetXdgSurface { id, surface } => {
                shell.surfaces += 1;
                let of = OfXdgSurface {
                    surface: call.clients.surfaces.name(&surface),
                    shell: call.object.clone(),
                };
                H::init(new, id, of);
            }
            Request::Pong { serial } => {
                if shell.asked.is_some() && shell.asked == Serial::new(serial) {
                    shell.asked = None;
                    let client = call.client.id();
                    return Some(ToplevelEvent::Ponged { client }.into());
                }
            }
            Request::Destroy if shell.surfaces > 0 => {
                call.object.post_error(
                    Error::DefunctSurfaces,
                    "there are xdg_surfaces left that it made",
                );
            }
            _ => {}
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, _: &Plain) -> Option<ClientEvent> {
        clients.shells.all.remove(&object.id());
        None
    }
}

/// Limit a number of a positioner, so that no sum of a few of them overflows. No screen is that
/// large.
fn limit(number: i32) -> i32 {
    const MAX: i32 = 1 << 20;
    number.clamp(-MAX, MAX)
}

impl Interface for wire::XdgPositioner {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::xdg_positioner::{ConstraintAdjustment as May, Error, Request};
        let refuse = |why| call.object.post_error(Error::InvalidInput, why);
        let rules = call.clients.shells.positioners.get_mut(&call.object.id())?;
        match request {
            Request::SetSize { width, height } => {
                if width < 1 || height < 1 {
                    refuse("a popup needs a width and a height");
                } else {
                    rules.size = (limit(width), limit(height));
                }
            }
            Request::SetAnchorRect {
                x,
                y,
                width,
                height,
            } => {
                // Without a width or a height it is a line or a point, which xdg-shell allows.
                if width < 0 || height < 0 {
                    refuse("an anchor rectangle has no size below 0");
                } else {
                    rules.anchor_rect = Place {
                        x: limit(x),
                        y: limit(y),
                        w: limit(width),
                        h: limit(height),
                    };
                }
            }
            // The numbers are the same for both.
            Request::SetAnchor {
                anchor: WEnum::Value(anchor),
            } => rules.anchor = sides(anchor as u32),
            Request::SetGravity {
                gravity: WEnum::Value(gravity),
            } => rules.gravity = sides(gravity as u32),
            Request::SetConstraintAdjustment {
                constraint_adjustment: WEnum::Value(may),
            } => {
                let (x, y) = &mut rules.adjust;
                x.flip = may.contains(May::FlipX);
                x.slide = may.contains(May::SlideX);
                x.resize = may.contains(May::ResizeX);
                y.flip = may.contains(May::FlipY);
                y.slide = may.contains(May::SlideY);
                y.resize = may.contains(May::ResizeY);
            }
            Request::SetOffset { x, y } => rules.offset = (limit(x), limit(y)),
            Request::SetReactive => rules.reactive = true,
            // The parent is where it is: what its app expects it to be is of no use.
            _ => {}
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, _: &Plain) -> Option<ClientEvent> {
        clients.shells.positioners.remove(&object.id());
        None
    }
}

/// An anchor or a gravity of xdg-shell.
const fn sides(number: u32) -> (Side, Side) {
    use Side::{End, Middle, Start};
    match number {
        1 => (Middle, Start),
        2 => (Middle, End),
        3 => (Start, Middle),
        4 => (End, Middle),
        5 => (Start, Start),
        6 => (Start, End),
        7 => (End, Start),
        8 => (End, End),
        _ => (Middle, Middle),
    }
}

impl<H> Clients<H> {
    pub(super) fn rules(&self, positioner: &wire::XdgPositioner) -> Positioner {
        let rules = self.shells.positioners.get(&positioner.id());
        rules.copied().unwrap_or_default()
    }
}

impl Interface for wire::XdgSurface {
    type Data = OfXdgSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::xdg_surface::{Error, Request};
        use wire::xdg_wm_base::Error as ShellError;
        let OfXdgSurface { surface, shell } = call.data;
        let surface = *surface;
        let Some(object) = call.clients.surfaces.object(surface).cloned() else {
            // The app destroyed the surface first. Each new object needs data, or an error.
            if matches!(
                request,
                Request::GetToplevel { .. } | Request::GetPopup { .. }
            ) {
                shell.post_error(ShellError::Role, "the surface is gone");
            }
            return None;
        };
        match request {
            Request::GetToplevel { id } => {
                if give_role(&object, TOPLEVEL).is_err() {
                    shell.post_error(ShellError::Role, "the surface is something else already");
                    return None;
                }
                let toplevel = H::init(new, id, surface);
                let kept = call.clients.surfaces.kept(surface)?;
                // A surface is one window. Another object for it does nothing.
                if kept.toplevel.is_none() {
                    kept.toplevel = Some(Toplevel::new(toplevel, call.object.clone()));
                    return Some(ToplevelEvent::Opened { surface }.into());
                }
            }
            Request::GetPopup {
                id,
                parent,
                positioner,
            } => {
                if give_role(&object, POPUP).is_err() {
                    shell.post_error(ShellError::Role, "the surface is something else already");
                    return None;
                }
                let popup = H::init(new, id, surface);
                let parent = parent.and_then(|p| Some(p.own_data()?.surface));
                let rules = call.clients.rules(&positioner);
                let kept = call.clients.surfaces.kept(surface)?;
                if kept.popup.is_none() {
                    kept.popup = Some(Popup::new(popup, call.object.clone(), parent, rules));
                    let event = PopupEvent::Opened {
                        surface,
                        parent,
                        rules,
                    };
                    return Some(event.into());
                }
            }
            Request::SetWindowGeometry {
                x,
                y,
                width: w,
                height: h,
            } => {
                if get_role(&object).is_none() {
                    call.object
                        .post_error(Error::NotConstructed, "it is no window and no menu yet");
                } else if w <= 0 || h <= 0 {
                    call.object
                        .post_error(Error::InvalidSize, "a window has a width and a height");
                } else {
                    let geometry = Some(Place { x, y, w, h });
                    call.clients
                        .surfaces
                        .say(surface, |said| said.shell.geometry = geometry);
                }
            }
            Request::AckConfigure { serial: raw } => {
                if get_role(&object).is_none() {
                    call.object
                        .post_error(Error::NotConstructed, "it is no window and no menu yet");
                    return None;
                }
                let kept = call.clients.surfaces.kept(surface)?;
                let is_window = kept.toplevel.is_some();
                let serial = Serial::new(raw).filter(|serial| {
                    let window = kept.toplevel.as_mut().map(|t| t.states.ack(*serial));
                    let menu = || kept.popup.as_mut().map(|p| p.places.ack(*serial));
                    window.or_else(menu).unwrap_or(false)
                });
                let Some(serial) = serial else {
                    shell.post_error(
                        ShellError::InvalidSurfaceState,
                        format!("{raw} was not sent, or was answered already"),
                    );
                    return None;
                };
                call.clients
                    .surfaces
                    .say(surface, |said| said.shell.acked = Some(serial));
                let act = crate::ToplevelAct::Answered(serial);
                return is_window.then(|| ToplevelEvent::Did { surface, act }.into());
            }
            Request::Destroy => {
                let kept = call.clients.surfaces.look(surface)?;
                let window = kept.toplevel.as_ref().map(|t| &t.xdg);
                let menu = kept.popup.as_ref().map(|p| &p.xdg);
                if window.or(menu) == Some(call.object) {
                    shell.post_error(ShellError::Role, "its window or menu is still there");
                }
            }
            _ => {}
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, _: &Self, of: &OfXdgSurface) -> Option<ClientEvent> {
        if let Some(shell) = clients.shells.all.get_mut(&of.shell.id()) {
            shell.surfaces -= 1;
        }
        None
    }
}

/// A list of numbers, as Wayland sends it.
pub(super) fn array(numbers: impl IntoIterator<Item = u32>) -> Vec<u8> {
    numbers.into_iter().flat_map(u32::to_ne_bytes).collect()
}

/// The role of `surface` ended with an object of it, and nothing stays of what was said for it.
pub(super) fn role_ended<H>(clients: &mut Clients<H>, surface: OfSurface) {
    let surfaces = &mut clients.surfaces;
    surfaces.say(surface, |said| said.shell = ShellSaid::default());
}
