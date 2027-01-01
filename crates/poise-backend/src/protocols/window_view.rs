//! Server implementation of `poise_window_view_v1` (version 1): a client says where on its surface
//! a window shows, and Poise draws the window there (`state/window_views.rs`).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use poise_math::Rect;
use smithay::wayland::compositor::{Cacheable, SurfaceData, with_states};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};

use crate::desktop_compat::is_unsandboxed;
use crate::state::PoiseState;

pub mod generated {
    #![allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
    #![allow(non_upper_case_globals, non_snake_case, unused_imports)]
    #![allow(missing_docs, clippy::all)]

    use wayland_server;
    use wayland_server::protocol::*;

    pub mod __interfaces {
        use wayland_server::backend as wayland_backend;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "../poise-wayland/protocols/poise-window-view-v1.xml"
        );
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("../poise-wayland/protocols/poise-window-view-v1.xml");
}

use generated::poise_window_view_manager_v1::{self as manager, PoiseWindowViewManagerV1};
use generated::poise_window_view_v1::{self as view, PoiseWindowViewV1};

/// What a client asked of one view.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewRequest {
    /// Unique in this process.
    pub id: u64,
    /// The window, by the identifier that clients know it by.
    pub window: Arc<str>,
    /// Where it shows, in surface coordinates.
    pub destination: Option<Rect>,
    /// The part of the window that shows; `None` is all of it.
    pub source: Option<Rect>,
    /// Top left, top right, bottom right, bottom left.
    pub radii: [f32; 4],
}

/// The views of a surface, from the bottom up, double-buffered with it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct SurfaceViews(pub Vec<ViewRequest>);

impl Cacheable for SurfaceViews {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        self.clone()
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// The views of a surface as of its last commit; `None` when it never had one.
pub(crate) fn committed_views(states: &SurfaceData) -> Option<Vec<ViewRequest>> {
    states.cached_state.has::<SurfaceViews>().then(|| {
        states
            .cached_state
            .get::<SurfaceViews>()
            .current()
            .0
            .clone()
    })
}

#[derive(Debug)]
pub struct WindowViewGlobalState {
    _global: wayland_server::backend::GlobalId,
}

impl WindowViewGlobalState {
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        let global = display.create_global::<PoiseState, PoiseWindowViewManagerV1, _>(1, ());
        Self { _global: global }
    }
}

#[derive(Debug)]
pub struct ViewData {
    id: u64,
    surface: Weak<WlSurface>,
}

impl ViewData {
    /// Change the views that the next commit of the surface applies.
    fn edit(&self, edit: impl FnOnce(&mut Vec<ViewRequest>)) {
        if let Ok(surface) = self.surface.upgrade() {
            with_states(&surface, |states| {
                edit(&mut states.cached_state.get::<SurfaceViews>().pending().0);
            });
        }
    }

    fn change(&self, change: impl FnOnce(&mut ViewRequest)) {
        self.edit(|views| {
            if let Some(view) = views.iter_mut().find(|v| v.id == self.id) {
                change(view);
            }
        });
    }
}

impl GlobalDispatch<PoiseWindowViewManagerV1, ()> for PoiseState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<PoiseWindowViewManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    // A client that may not capture windows may not show them either.
    fn can_view(client: Client, _data: &()) -> bool {
        is_unsandboxed(&client)
    }
}

impl Dispatch<PoiseWindowViewManagerV1, ()> for PoiseState {
    fn request(
        _state: &mut Self,
        client: &Client,
        resource: &PoiseWindowViewManagerV1,
        request: manager::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let manager::Request::GetView {
            id,
            surface,
            identifier,
        } = request
        else {
            return;
        };
        let data = ViewData {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            surface: surface.downgrade(),
        };
        if !is_unsandboxed(client) {
            data_init.init(id, data);
            resource.post_error(
                manager::Error::NotAllowed,
                "this client may not see other windows",
            );
            return;
        }
        let view = ViewRequest {
            id: data.id,
            window: identifier.into(),
            destination: None,
            source: None,
            radii: [0.0; 4],
        };
        data.edit(|views| views.push(view));
        data_init.init(id, data);
    }
}

impl Dispatch<PoiseWindowViewV1, ViewData> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &PoiseWindowViewV1,
        request: view::Request,
        data: &ViewData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let rect = |x, y, w, h| Rect::new(x as f32, y as f32, w as f32, h as f32);
        match request {
            view::Request::SetDestination {
                x,
                y,
                width,
                height,
            } => {
                if width <= 0.0 || height <= 0.0 {
                    resource.post_error(view::Error::InvalidValue, "an empty destination");
                    return;
                }
                data.change(|v| v.destination = Some(rect(x, y, width, height)));
            }
            view::Request::SetSource {
                x,
                y,
                width,
                height,
            } => {
                let whole = [x, y, width, height].iter().all(|v| *v == -1.0);
                if !whole && (width <= 0.0 || height <= 0.0) {
                    resource.post_error(view::Error::InvalidValue, "an empty source");
                    return;
                }
                data.change(|v| v.source = (!whole).then(|| rect(x, y, width, height)));
            }
            view::Request::SetCornerRadii {
                top_left,
                top_right,
                bottom_right,
                bottom_left,
            } => {
                let radii = [top_left, top_right, bottom_right, bottom_left];
                if radii.iter().any(|r| *r < 0.0) {
                    resource.post_error(view::Error::InvalidValue, "a negative radius");
                    return;
                }
                data.change(|v| v.radii = radii.map(|r| r as f32));
            }
            view::Request::Destroy => {}
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: wayland_server::backend::ClientId,
        _resource: &PoiseWindowViewV1,
        data: &ViewData,
    ) {
        data.edit(|views| views.retain(|v| v.id != data.id));
    }
}
