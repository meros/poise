//! `poise_window_view_v1`: an app says where on its surface another window shows, and Poise draws it
//! there.

use std::sync::Arc;

use poise_math::Rect;
use poise_types::SurfaceId;
use wayland_server::{DataInit, Resource};

use crate::dispatch::{Audience, Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, Clients, Surfaces};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use crate::own::window_view::{
        poise_window_view_manager_v1::{self, PoiseWindowViewManagerV1},
        poise_window_view_v1::{self, PoiseWindowViewV1},
    };
}

/// What an app asked of one view.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowView {
    /// Unique in this process.
    pub id: u64,
    /// The window, by the word that apps know it by. It can be one that there is not.
    pub window: Arc<str>,
    /// Where it shows, in the surface's coordinates. `None`: nowhere yet.
    pub destination: Option<Rect>,
    /// The part of the window that shows. `None`: all of it.
    pub source: Option<Rect>,
    /// Top left, top right, bottom right, bottom left.
    pub radii: [f32; 4],
}

/// The views themselves are in what the app says of their surface.
#[derive(Debug, Default)]
pub(crate) struct Views {
    /// The number that a view got last.
    last: u64,
}

/// The data of a view. Its surface may be gone before it.
#[derive(Debug, Clone, Copy)]
pub struct OfView {
    view: u64,
    surface: SurfaceId,
}

impl OfView {
    fn change(self, surfaces: &mut Surfaces, change: impl FnOnce(&mut WindowView)) {
        surfaces.say(self.surface, |said| {
            if let Some(view) = said.views.iter_mut().find(|v| v.id == self.view) {
                change(view);
            }
        });
    }
}

/// `None`: it is empty.
fn area([x, y, w, h]: [f64; 4]) -> Option<Rect> {
    (w > 0.0 && h > 0.0).then(|| Rect::new(x as f32, y as f32, w as f32, h as f32))
}

impl Global for wire::PoiseWindowViewManagerV1 {
    const VERSION: u32 = 1;
    /// An app that may not take pictures of windows may not show them either.
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Interface for wire::PoiseWindowViewManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::poise_window_view_manager_v1::Request;
        if let Request::GetView {
            id,
            surface,
            identifier,
        } = request
        {
            let Clients {
                surfaces, views, ..
            } = call.clients;
            views.last += 1;
            let (surface, _) = surfaces.entry(&surface);
            let view = WindowView {
                id: views.last,
                window: identifier.into(),
                destination: None,
                source: None,
                radii: [0.0; 4],
            };
            surfaces.say(surface, |said| said.views.push(view));
            let view = views.last;
            H::init(new, id, OfView { view, surface });
        }
        None
    }
}

impl Interface for wire::PoiseWindowViewV1 {
    type Data = OfView;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::poise_window_view_v1::{Error, Request};
        let wrong = |what: &str| {
            call.object.post_error(Error::InvalidValue, what);
            None
        };
        let surfaces = &mut call.clients.surfaces;
        match request {
            Request::SetDestination {
                x,
                y,
                width,
                height,
            } => {
                let Some(to) = area([x, y, width, height]) else {
                    return wrong("an empty destination");
                };
                call.data.change(surfaces, |v| v.destination = Some(to));
            }
            Request::SetSource {
                x,
                y,
                width,
                height,
            } => {
                let all = [x, y, width, height];
                let part = area(all);
                if part.is_none() && all != [-1.0; 4] {
                    return wrong("an empty source");
                }
                call.data.change(surfaces, |v| v.source = part);
            }
            Request::SetCornerRadii {
                top_left,
                top_right,
                bottom_right,
                bottom_left,
            } => {
                let radii = [top_left, top_right, bottom_right, bottom_left];
                if radii.iter().any(|r| *r < 0.0) {
                    return wrong("a negative radius");
                }
                let radii = radii.map(|r| r as f32);
                call.data.change(surfaces, |v| v.radii = radii);
            }
            Request::Destroy => {}
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, _: &Self, of: &OfView) -> Option<ClientEvent> {
        let surfaces = &mut clients.surfaces;
        surfaces.say(of.surface, |said| said.views.retain(|v| v.id != of.view));
        None
    }
}
