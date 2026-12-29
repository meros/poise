//! Server implementation of `xdg_toplevel_drag_v1` (version 1).
//!
//! A drag of an app takes one of its windows along: a tab that is dragged out of a browser. This
//! file knows which window goes with which `wl_data_source`, and tells a client what it does wrong.
//! What happens on the screen is in [`crate::app_drag`].

use std::collections::{HashMap, HashSet};

use wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel;
use wayland_protocols::xdg::toplevel_drag::v1::server::xdg_toplevel_drag_manager_v1::{
    self as manager_proto, XdgToplevelDragManagerV1,
};
use wayland_protocols::xdg::toplevel_drag::v1::server::xdg_toplevel_drag_v1::{
    self as drag_proto, XdgToplevelDragV1,
};
use wayland_server::backend::{ClientId, GlobalId, ObjectId};
use wayland_server::protocol::wl_data_source::WlDataSource;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

/// The window that goes with a drag.
#[derive(Debug, Clone)]
pub struct Attached {
    pub surface: WlSurface,
    /// The point of its geometry that the pointer has it by.
    pub offset: (i32, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Waiting,
    Running,
    Ended,
}

#[derive(Debug)]
struct Drag {
    object: XdgToplevelDragV1,
    manager: XdgToplevelDragManagerV1,
    attached: Option<Attached>,
    phase: Phase,
}

/// What the protocol asks of the rest of the engine.
pub trait ToplevelDragHandler {
    fn toplevel_drag_state(&mut self) -> &mut ToplevelDragState;

    fn surface_of(&self, toplevel: &XdgToplevel) -> Option<WlSurface>;

    /// Whether `surface` is a window now: it is mapped.
    fn is_window(&self, surface: &WlSurface) -> bool;

    /// A window was attached to the drag of `source`.
    fn toplevel_attached(&mut self, source: &WlDataSource);
}

/// The toplevel drags of all clients, by their source.
pub struct ToplevelDragState {
    _global: GlobalId,
    drags: HashMap<ObjectId, Drag>,
    /// Sources that are a selection or an ordinary drag.
    used: HashSet<ObjectId>,
}

impl ToplevelDragState {
    pub fn new<D>(display: &DisplayHandle) -> Self
    where
        D: GlobalDispatch<XdgToplevelDragManagerV1, ()> + 'static,
    {
        Self {
            _global: display.create_global::<D, XdgToplevelDragManagerV1, _>(1, ()),
            drags: HashMap::new(),
            used: HashSet::new(),
        }
    }

    /// Whether `source` is for a toplevel drag that did not begin yet.
    #[must_use]
    pub fn waits(&self, source: &WlDataSource) -> bool {
        (self.drags.get(&source.id())).is_some_and(|d| d.phase == Phase::Waiting)
    }

    /// The window that goes with the drag of `source`.
    #[must_use]
    pub fn attached(&self, source: &WlDataSource) -> Option<&Attached> {
        self.drags.get(&source.id())?.attached.as_ref()
    }

    /// `source` is a selection from now on, or an ordinary drag. `false`, and the client is told,
    /// when it is there for a toplevel drag.
    pub fn use_otherwise(&mut self, source: &WlDataSource) -> bool {
        let Some(drag) = self.drags.get(&source.id()) else {
            self.used.insert(source.id());
            return true;
        };
        drag.manager.post_error(
            manager_proto::Error::InvalidSource,
            "the data source is for a toplevel drag",
        );
        false
    }

    pub(crate) fn begin(&mut self, source: &WlDataSource) {
        self.set_phase(source, Phase::Running);
    }

    pub(crate) fn end(&mut self, source: &WlDataSource) {
        self.set_phase(source, Phase::Ended);
    }

    fn set_phase(&mut self, source: &WlDataSource, phase: Phase) {
        if let Some(drag) = self.drags.get_mut(&source.id()) {
            drag.phase = phase;
            if phase == Phase::Ended {
                drag.attached = None;
            }
        }
    }

    /// The surface `key` is no window any more: it goes with no drag until it is attached again.
    pub(crate) fn detach(&mut self, key: &ObjectId) {
        for drag in self.drags.values_mut() {
            (drag.attached).take_if(|attached| attached.surface.id() == *key);
        }
    }

    pub(crate) fn forget_source(&mut self, source: &ObjectId) {
        self.drags.remove(source);
        self.used.remove(source);
    }
}

impl<D> GlobalDispatch<XdgToplevelDragManagerV1, (), D> for ToplevelDragState
where
    D: GlobalDispatch<XdgToplevelDragManagerV1, ()>
        + Dispatch<XdgToplevelDragManagerV1, ()>
        + 'static,
{
    fn bind(
        _state: &mut D,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelDragManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, D>,
    ) {
        data_init.init(resource, ());
    }
}

impl<D> Dispatch<XdgToplevelDragManagerV1, (), D> for ToplevelDragState
where
    D: Dispatch<XdgToplevelDragManagerV1, ()>
        + Dispatch<XdgToplevelDragV1, WlDataSource>
        + ToplevelDragHandler
        + 'static,
{
    fn request(
        state: &mut D,
        _client: &Client,
        manager: &XdgToplevelDragManagerV1,
        request: manager_proto::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        let manager_proto::Request::GetXdgToplevelDrag { id, data_source } = request else {
            return;
        };
        let object = data_init.init(id, data_source.clone());
        let this = state.toplevel_drag_state();
        let key = data_source.id();
        if this.used.contains(&key) || this.drags.contains_key(&key) {
            manager.post_error(
                manager_proto::Error::InvalidSource,
                "the data source is used already",
            );
            return;
        }
        let drag = Drag {
            object,
            manager: manager.clone(),
            attached: None,
            phase: Phase::Waiting,
        };
        this.drags.insert(key, drag);
    }
}

impl<D> Dispatch<XdgToplevelDragV1, WlDataSource, D> for ToplevelDragState
where
    D: Dispatch<XdgToplevelDragV1, WlDataSource> + ToplevelDragHandler + 'static,
{
    fn request(
        state: &mut D,
        _client: &Client,
        object: &XdgToplevelDragV1,
        request: drag_proto::Request,
        source: &WlDataSource,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        let phase = |state: &mut D| {
            let drags = &state.toplevel_drag_state().drags;
            drags.get(&source.id()).map(|drag| drag.phase)
        };
        match request {
            drag_proto::Request::Destroy if phase(state) == Some(Phase::Running) => {
                object.post_error(drag_proto::Error::OngoingDrag, "the drag has not ended");
            }
            drag_proto::Request::Attach {
                toplevel,
                x_offset,
                y_offset,
            } => {
                // What comes after the end moves nothing.
                if phase(state).is_none_or(|phase| phase == Phase::Ended) {
                    return;
                }
                let Some(surface) = state.surface_of(&toplevel) else {
                    return;
                };
                let before = state.toplevel_drag_state().attached(source).cloned();
                if before.is_some_and(|attached| state.is_window(&attached.surface)) {
                    object.post_error(
                        drag_proto::Error::ToplevelAttached,
                        "a toplevel is attached already",
                    );
                    return;
                }
                if let Some(drag) = state.toplevel_drag_state().drags.get_mut(&source.id()) {
                    drag.attached = Some(Attached {
                        surface,
                        offset: (x_offset, y_offset),
                    });
                }
                state.toplevel_attached(source);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut D,
        _client: ClientId,
        object: &XdgToplevelDragV1,
        source: &WlDataSource,
    ) {
        let this = state.toplevel_drag_state();
        let key = source.id();
        if (this.drags.get(&key)).is_some_and(|drag| drag.object == *object) {
            this.drags.remove(&key);
            // It was there for a drag, which was or never will be.
            if source.is_alive() {
                this.used.insert(key);
            }
        }
    }
}

/// Delegate `xdg_toplevel_drag_v1` dispatch to [`ToplevelDragState`].
#[macro_export]
macro_rules! delegate_toplevel_drag {
    ($ty:ty) => {
        wayland_server::delegate_global_dispatch!($ty: [
            wayland_protocols::xdg::toplevel_drag::v1::server::xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1: ()
        ] => $crate::protocols::toplevel_drag::ToplevelDragState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols::xdg::toplevel_drag::v1::server::xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1: ()
        ] => $crate::protocols::toplevel_drag::ToplevelDragState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols::xdg::toplevel_drag::v1::server::xdg_toplevel_drag_v1::XdgToplevelDragV1:
                wayland_server::protocol::wl_data_source::WlDataSource
        ] => $crate::protocols::toplevel_drag::ToplevelDragState);
    };
}
