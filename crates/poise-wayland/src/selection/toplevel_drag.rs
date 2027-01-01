//! `xdg_toplevel_drag_v1`: a drag takes one of its app's windows along. A tab that is dragged out of a
//! browser is one.
//!
//! Here is which window goes with which source. How it moves is for the host.

use poise_types::SurfaceId;
use wayland_server::{DataInit, Resource};

use super::wire;
use super::{Selections, SourceId};
use crate::dispatch::{Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, Clients, DragEvent};

/// A source is for a drag with a window.
#[derive(Debug)]
pub(super) struct Carry {
    object: wire::XdgToplevelDragV1,
    /// It hears when the source is used for something else.
    manager: wire::XdgToplevelDragManagerV1,
    window: Option<Attached>,
    phase: Phase,
}

#[derive(Debug)]
struct Attached {
    surface: SurfaceId,
    held: (i32, i32),
    /// It is a window now. Until then another can take its place.
    shows: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Waits,
    Runs,
    Ended,
}

impl Selections {
    fn carry(&mut self, source: SourceId) -> Option<&mut Carry> {
        self.sources.get_mut(&source)?.carry.as_mut()
    }

    /// Whether `source` is for a drag with a window that runs.
    pub(super) fn carries(&self, source: SourceId) -> bool {
        let carry = self.sources.get(&source).and_then(|s| s.carry.as_ref());
        carry.is_some_and(|carry| carry.phase == Phase::Runs)
    }

    /// Whether `source` is for a drag with a window that did not begin yet.
    pub(super) fn waits_for_window(&self, source: SourceId) -> bool {
        let carry = self.sources.get(&source).and_then(|s| s.carry.as_ref());
        carry.is_some_and(|carry| carry.phase == Phase::Waits)
    }

    /// `source` is copied, or dragged without a window. `false`, and its app is told, when it is there
    /// for a drag with one.
    pub(super) fn use_plainly(&mut self, source: SourceId) -> bool {
        let Some(source) = self.sources.get_mut(&source) else {
            return true;
        };
        let Some(carry) = &source.carry else {
            source.used = true;
            return true;
        };
        let why = "the data source is for a toplevel drag";
        let error = wire::xdg_toplevel_drag_manager_v1::Error::InvalidSource;
        carry.manager.post_error(error, why);
        false
    }

    pub(super) fn carry_begins(&mut self, source: SourceId) {
        if let Some(carry) = self.carry(source) {
            carry.phase = Phase::Runs;
        }
    }

    pub(super) fn carry_ends(&mut self, source: SourceId) {
        if let Some(carry) = self.carry(source) {
            carry.phase = Phase::Ended;
            carry.window = None;
        }
    }
}

impl<H> Clients<H> {
    /// Whether the running drag can take a window along.
    #[must_use]
    pub fn drag_can_carry(&self) -> bool {
        let source = self.selections.drag.as_ref().and_then(super::Drag::source);
        source.is_some_and(|source| self.selections.carries(source))
    }

    /// The window that goes with the running drag, and the point of it that the pointer has.
    #[must_use]
    pub fn dragged_window(&self) -> Option<(SurfaceId, (i32, i32))> {
        let source = self.selections.drag.as_ref()?.source()?;
        let carry = self.selections.sources.get(&source)?.carry.as_ref()?;
        let window = carry.window.as_ref()?;
        Some((window.surface, window.held))
    }

    /// `surface` is a window now. An answer to [`DragEvent::WindowAttached`] too, if it is one then.
    pub fn dragged_window_shows(&mut self, surface: SurfaceId) {
        for window in self.selections.windows() {
            window.shows |= window.surface == surface;
        }
    }

    /// `surface` is no window any more. It goes with no drag until its app attaches it again.
    pub fn detach_from_drag(&mut self, surface: SurfaceId) {
        for source in self.selections.sources.values_mut() {
            if let Some(carry) = &mut source.carry {
                carry.window.take_if(|window| window.surface == surface);
            }
        }
    }
}

impl Selections {
    fn windows(&mut self) -> impl Iterator<Item = &mut Attached> {
        let carries = self.sources.values_mut().filter_map(|s| s.carry.as_mut());
        carries.filter_map(|carry| carry.window.as_mut())
    }
}

impl Global for wire::XdgToplevelDragManagerV1 {
    const VERSION: u32 = 1;
}

impl Interface for wire::XdgToplevelDragManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::xdg_toplevel_drag_manager_v1::{Error, Request};
        let Request::GetXdgToplevelDrag { id, data_source } = request else {
            return None;
        };
        let id_of_source = *data_source.own_data()?;
        let object = H::init(new, id, id_of_source);
        let source = call.clients.selections.sources.get_mut(&id_of_source)?;
        if source.used || source.carry.is_some() {
            let why = "the data source is used already";
            call.object.post_error(Error::InvalidSource, why);
            return None;
        }
        source.carry = Some(Carry {
            object,
            manager: call.object.clone(),
            window: None,
            phase: Phase::Waits,
        });
        None
    }
}

impl Interface for wire::XdgToplevelDragV1 {
    type Data = SourceId;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::xdg_toplevel_drag_v1::{Error, Request};
        match request {
            Request::Destroy => {
                if call.clients.selections.carries(*call.data) {
                    let why = "the drag has not ended";
                    call.object.post_error(Error::OngoingDrag, why);
                }
                None
            }
            Request::Attach {
                toplevel,
                x_offset,
                y_offset,
            } => {
                let surface = call.clients.toplevel_of(&toplevel)?;
                let carry = call.clients.selections.carry(*call.data)?;
                // What comes after the end moves nothing.
                if carry.phase == Phase::Ended {
                    return None;
                }
                if carry.window.as_ref().is_some_and(|window| window.shows) {
                    let why = "a toplevel is attached already";
                    call.object.post_error(Error::ToplevelAttached, why);
                    return None;
                }
                carry.window = Some(Attached {
                    surface,
                    held: (x_offset, y_offset),
                    shows: false,
                });
                Some(DragEvent::WindowAttached { surface }.into())
            }
            _ => None,
        }
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        source: &SourceId,
    ) -> Option<ClientEvent> {
        let source = clients.selections.sources.get_mut(source)?;
        if source.carry.take_if(|c| c.object == *object).is_some() {
            // It was there for a drag, which was or never will be.
            source.used = true;
        }
        None
    }
}
