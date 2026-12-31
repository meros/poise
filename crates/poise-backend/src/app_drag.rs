//! A drag of an app that can take a window along (`xdg_toplevel_drag_v1`): a tab that is dragged out
//! of a browser is a window from there on, and one again with others when it is let go on a row of
//! tabs.
//!
//! Two things go on at once. The drag is the app's: what the pointer is over gets the offer, and the
//! app says what it takes. And the window is carried by the shell, as any that the pointer takes
//! somewhere ([`Request::Carry`]). It takes no hits then, so the target is what lies below it. The
//! shell hears of the pointer once a frame, as with a drag of its own.
//!
//! Smithay's drag for a client only says `cancelled` when nothing took the drop, and then no app
//! could tell a tab let go over the desktop from one given up with Escape. So this one runs as a drag
//! of the compositor's, and what that is told goes on to the source.

use std::os::fd::{AsFd, OwnedFd};

use poise_math::{Point, Rect};
use poise_shell::{Event, Request};
use poise_types::WindowId;
use smithay::input::Seat;
use smithay::input::pointer::{MotionEvent, PointerHandle};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_data_device::{self, WlDataDevice};
use smithay::reexports::wayland_server::protocol::wl_data_device_manager::DndAction;
use smithay::reexports::wayland_server::protocol::wl_data_source::{self, WlDataSource};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point as SmithayPoint, SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::give_role;
use smithay::wayland::selection::data_device::{self, DND_ICON_ROLE, ServerDndGrabHandler};
use tracing::debug;

use crate::protocols::toplevel_drag::{ToplevelDragHandler, ToplevelDragState};
use crate::state::PoiseState;

/// The last drag that can take a window along. After its end its source still hears of what the
/// target does with the drop.
#[derive(Debug)]
pub(crate) struct AppDrag {
    source: WlDataSource,
    /// The window that the shell carries for it.
    carried: Option<WindowId>,
    /// The surface that the pointer is over, and where its corner is.
    over: Option<(WlSurface, SmithayPoint<f64, Logical>)>,
    phase: Phase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Runs,
    /// It is being given up.
    Cancelling,
    /// The grab is over, and the shell does not know yet.
    Ended {
        dropped: bool,
    },
    Over,
}

impl AppDrag {
    fn runs(&self) -> bool {
        self.phase == Phase::Runs
    }
}

impl PoiseState {
    /// `source`, which is for a toplevel drag, begins to be dragged.
    pub(crate) fn start_app_drag(
        &mut self,
        device: &WlDataDevice,
        source: &WlDataSource,
        icon: Option<WlSurface>,
        serial: u32,
    ) {
        let serial = Serial::from(serial);
        let start = (self.seat.get_pointer()).filter(|pointer| pointer.has_grab(serial));
        let Some(start) = start.and_then(|pointer| pointer.grab_start_data()) else {
            debug!("no button is down for this drag");
            self.toplevel_drag.end(source);
            source.cancelled();
            return;
        };
        if let Some(icon) = icon {
            if give_role(&icon, DND_ICON_ROLE).is_err() {
                device.post_error(
                    wl_data_device::Error::Role,
                    "Given surface already has an other role",
                );
                return;
            }
            self.start_dnd_icon(icon);
        }
        self.toplevel_drag.begin(source);
        self.app_drag = Some(AppDrag {
            source: source.clone(),
            carried: None,
            over: None,
            phase: Phase::Runs,
        });
        let metadata = data_device::with_source_metadata(source, Clone::clone);
        let (dh, seat) = (self.display_handle.clone(), self.seat.clone());
        let metadata = metadata.unwrap_or_default();
        data_device::start_dnd(&dh, &seat, self, serial, Some(start), None, metadata);
        self.carry_attached();
        // The target does not wait for the mouse to move.
        self.send_motion_to_scene(self.now_ms() as u32);
    }

    /// The point by which the running drag has the window of `surface`, if it does.
    pub(crate) fn app_drag_holds(&self, surface: &WlSurface) -> Option<(i32, i32)> {
        let drag = self.app_drag.as_ref().filter(|drag| drag.runs())?;
        let attached = self.toplevel_drag.attached(&drag.source)?;
        (attached.surface == *surface).then_some(attached.offset)
    }

    pub(crate) fn app_drag_runs(&self) -> bool {
        self.app_drag.as_ref().is_some_and(AppDrag::runs)
    }

    /// Whether the shell carries a window for a drag of an app.
    pub(crate) fn app_drag_carries(&self) -> bool {
        self.app_drag.as_ref().is_some_and(|d| d.carried.is_some())
    }

    /// What tells the shell that the drag has `window`, by the point `held`.
    pub(crate) fn carry_for_app(&mut self, window: WindowId, held: (i32, i32)) -> Event {
        if let Some(drag) = &mut self.app_drag {
            drag.carried = Some(window);
        }
        let held = Point::new(held.0 as f32, held.1 as f32);
        let request = Request::Carry { held };
        Event::Request { window, request }
    }

    /// The window that goes with the drag is there already: the shell carries it.
    fn carry_attached(&mut self) {
        let drag = self.app_drag.as_ref().filter(|drag| drag.runs());
        let attached = drag.and_then(|drag| self.toplevel_drag.attached(&drag.source));
        let Some((surface, held)) = attached.map(|a| (a.surface.id(), a.offset)) else {
            return;
        };
        if let Some(&window) = self.surface_to_window.get(&surface) {
            let event = self.carry_for_app(window, held);
            self.deliver(&event);
        }
    }

    /// The window goes away: nothing carries it any more.
    pub(crate) fn drop_carried_window(&mut self, window: WindowId) {
        if let Some(drag) = &mut self.app_drag {
            drag.carried.take_if(|carried| *carried == window);
        }
    }

    /// The pointer leaves a surface: that hears first where it went. A browser that only hears
    /// `leave` takes the tab to be where it heard of it last, at the edge of its page, and a wait
    /// there means to it that the tab is to be next to the page.
    pub(crate) fn lead_app_drag_out(
        &mut self,
        pointer: &PointerHandle<Self>,
        to: Option<&(WlSurface, SmithayPoint<f64, Logical>)>,
        time: u32,
    ) {
        let Some(drag) = self.app_drag.as_mut().filter(|drag| drag.runs()) else {
            return;
        };
        let from = std::mem::replace(&mut drag.over, to.cloned());
        let left = from.filter(|(from, _)| from.is_alive() && to.is_none_or(|(to, _)| to != from));
        if left.is_some() {
            let event = MotionEvent {
                location: (f64::from(self.pointer_pos.x), f64::from(self.pointer_pos.y)).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time,
            };
            pointer.motion(self, left, &event);
        }
    }

    /// Give the drag up: the app is told so, and the window is where it was.
    pub(crate) fn cancel_app_drag(&mut self) {
        let Some(drag) = self.app_drag.as_mut().filter(|drag| drag.runs()) else {
            return;
        };
        drag.phase = Phase::Cancelling;
        self.end_drag_nowhere();
        self.settle_app_drag();
    }

    /// End the grab of a drag, and drop nothing.
    fn end_drag_nowhere(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let event = MotionEvent {
            location: (f64::from(self.pointer_pos.x), f64::from(self.pointer_pos.y)).into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: self.now_ms() as u32,
        };
        // The end of the grab drops on what it is over, so first move it off.
        pointer.motion(self, None, &event);
        pointer.unset_grab(self, event.serial, event.time);
        pointer.frame(self);
    }

    /// The source of a drag is gone, with its client or without.
    pub(crate) fn drag_source_destroyed(&mut self, source: &ObjectId) {
        if (self.app_drag.as_ref()).is_some_and(|drag| drag.source.id() == *source) {
            self.cancel_app_drag();
            self.app_drag = None;
        }
        let plain = (self.plain_drag).take_if(|(dragged, _)| dragged.id() == *source);
        let runs = |serial| (self.seat.get_pointer()).is_some_and(|p| p.has_grab(serial));
        if plain.is_some_and(|(_, serial)| runs(serial)) {
            self.end_drag_nowhere();
            self.refocus_pointer();
        }
        self.toplevel_drag.forget_source(source);
    }

    /// Tell the shell that the drag ended. Smithay says so while it holds the pointer, when no call
    /// to the shell can be made: whoever may end the grab calls this after.
    pub(crate) fn settle_app_drag(&mut self) {
        let Some(drag) = &mut self.app_drag else {
            return;
        };
        let Phase::Ended { dropped } = drag.phase else {
            return;
        };
        drag.phase = Phase::Over;
        let (source, carried) = (drag.source.clone(), drag.carried);
        self.toplevel_drag.end(&source);
        if let Some(window) = carried {
            // It hears first where the pointer went last, so the drag still has the window.
            let request = Request::CarryEnd { dropped };
            self.deliver(&Event::Request { window, request });
            self.drop_carried_window(window);
            self.set_takes_hits(window, true);
        }
        self.refocus_pointer();
    }

    /// The carried window is no target. Runs once the look has drawn it, which can give it new
    /// nodes.
    pub(crate) fn keep_carried_out_of_hits(&mut self) {
        if let Some(window) = self.app_drag.as_ref().and_then(|drag| drag.carried) {
            self.set_takes_hits(window, false);
        }
    }

    fn set_takes_hits(&mut self, window: WindowId, takes: bool) {
        let anchor = self.window_anchor(window);
        // Its frame and all that is in it.
        let frame = anchor.and_then(|node| self.scene.get(node)?.parent);
        if let Some(frame) = frame {
            let place = (!takes).then_some(Rect::ZERO);
            self.scene.set_hit_place(frame, place);
        }
    }

    /// Something for the source of the drag, unless that is gone.
    fn tell_drag_source(&self, since: u32, tell: impl FnOnce(&WlDataSource)) {
        let source = self.app_drag.as_ref().map(|drag| &drag.source);
        if let Some(source) = source.filter(|s| s.is_alive() && s.version() >= since) {
            tell(source);
        }
    }
}

impl ToplevelDragHandler for PoiseState {
    fn toplevel_drag_state(&mut self) -> &mut ToplevelDragState {
        &mut self.toplevel_drag
    }

    fn surface_of(&self, toplevel: &XdgToplevel) -> Option<WlSurface> {
        let toplevel = self.xdg_shell_state.get_toplevel(toplevel)?;
        Some(toplevel.wl_surface().clone())
    }

    fn is_window(&self, surface: &WlSurface) -> bool {
        self.surface_to_window.contains_key(&surface.id())
    }

    fn toplevel_attached(&mut self, source: &WlDataSource) {
        if (self.app_drag.as_ref()).is_some_and(|drag| drag.source == *source) {
            self.carry_attached();
        }
    }
}

/// Smithay calls these while it holds the pointer: they only pass on what the source hears.
impl ServerDndGrabHandler for PoiseState {
    fn accept(&mut self, mime_type: Option<String>, _seat: Seat<Self>) {
        self.tell_drag_source(1, |source| source.target(mime_type));
    }

    fn action(&mut self, action: DndAction, _seat: Seat<Self>) {
        self.tell_drag_source(wl_data_source::EVT_ACTION_SINCE, |s| s.action(action));
    }

    fn dropped(&mut self, _seat: Seat<Self>) {
        self.end_dnd_icon();
        let Some(drag) = &mut self.app_drag else {
            return;
        };
        let dropped = drag.runs();
        drag.phase = Phase::Ended { dropped };
        if dropped {
            let since = wl_data_source::EVT_DND_DROP_PERFORMED_SINCE;
            self.tell_drag_source(since, WlDataSource::dnd_drop_performed);
        }
    }

    fn cancelled(&mut self, _seat: Seat<Self>) {
        self.tell_drag_source(1, WlDataSource::cancelled);
    }

    fn send(&mut self, mime_type: String, fd: OwnedFd, _seat: Seat<Self>) {
        self.tell_drag_source(1, |source| source.send(mime_type, fd.as_fd()));
    }

    fn finished(&mut self, _seat: Seat<Self>) {
        let since = wl_data_source::EVT_DND_FINISHED_SINCE;
        self.tell_drag_source(since, WlDataSource::dnd_finished);
    }
}

crate::delegate_toplevel_drag!(PoiseState);
