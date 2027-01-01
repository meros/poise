//! `wp_content_type_v1`: an app says what it shows, such as a video or a game.

use wayland_server::{DataInit, Resource, WEnum};

use crate::dispatch::{Call, Global, Host, Interface, OfSurface, Plain};
use crate::surfaces::Only;
use crate::{ClientEvent, Clients};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::wp::content_type::v1::server::{
        wp_content_type_manager_v1::{self, WpContentTypeManagerV1},
        wp_content_type_v1::{self, WpContentTypeV1},
    };
}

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
            if !kept.claim(Only::ContentType) {
                call.object.post_error(
                    Error::AlreadyConstructed,
                    "the surface has a wp_content_type_v1 already",
                );
                return None;
            }
            H::init(new, id, surface);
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
            let surfaces = &mut call.clients.surfaces;
            surfaces.say(*call.data, |said| said.content = content);
        }
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        let surfaces = &mut clients.surfaces;
        surfaces.unsay(*surface, Only::ContentType, |said| {
            said.content = ContentType::Unknown;
        });
        None
    }
}
