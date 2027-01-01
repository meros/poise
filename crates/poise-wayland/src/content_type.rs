//! `wp_content_type_v1`: an app says what it shows, such as a video or a game.

use smithay::wayland::compositor::{Cacheable, with_states};
use wayland_server::{DataInit, DisplayHandle, Resource, WEnum};

use poise_types::SurfaceId;

use crate::dispatch::{Call, Global, Host, Interface, OfSurface, Plain, wire};
use crate::{ClientEvent, Clients, Surfaces};

/// What a surface shows, as its app says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ContentType {
    /// It said nothing.
    #[default]
    Unknown,
    Photo,
    Video,
    Game,
}

/// Changes with the commit of the surface. The copy has those until #292.
#[derive(Debug, Clone, Copy, Default)]
struct Said(ContentType);

impl Cacheable for Said {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _: &DisplayHandle) {
        *into = self;
    }
}

impl<H> Clients<H> {
    /// What `surface` shows, as of its last commit.
    #[must_use]
    pub fn content_type(&self, surface: SurfaceId) -> ContentType {
        let Some(object) = self.surfaces.object(surface) else {
            return ContentType::default();
        };
        with_states(object, |states| {
            states.cached_state.get::<Said>().current().0
        })
    }
}

fn say(surfaces: &Surfaces, surface: SurfaceId, content: ContentType) {
    if let Some(object) = surfaces.object(surface) {
        with_states(object, |states| {
            states.cached_state.get::<Said>().pending().0 = content;
        });
    }
}

impl Global for wire::WpContentTypeManagerV1 {
    const VERSION: u32 = 1;
}

impl Interface for wire::WpContentTypeManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_content_type_manager_v1::{Error, Request};
        if let Request::GetSurfaceContentType { id, surface } = request {
            let (surface, kept) = call.clients.surfaces.entry(&surface);
            if kept.content_type {
                call.object.post_error(
                    Error::AlreadyConstructed,
                    "the surface has a wp_content_type_v1 already",
                );
                return None;
            }
            kept.content_type = true;
            new.init(id, surface);
        }
        None
    }
}

impl Interface for wire::WpContentTypeV1 {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_content_type_v1::{Request, Type};
        if let Request::SetContentType { content_type } = request {
            let content = match content_type {
                WEnum::Value(Type::None) => ContentType::Unknown,
                WEnum::Value(Type::Photo) => ContentType::Photo,
                WEnum::Value(Type::Video) => ContentType::Video,
                WEnum::Value(Type::Game) => ContentType::Game,
                // A kind that is newer than this.
                _ => return None,
            };
            say(&call.clients.surfaces, *call.data, content);
        }
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        if let Some(kept) = clients.surfaces.kept(*surface) {
            kept.content_type = false;
            say(&clients.surfaces, *surface, ContentType::Unknown);
        }
        None
    }
}
