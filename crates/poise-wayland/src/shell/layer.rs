//! `zwlr_layer_shell_v1`: bars, wallpapers, launchers and notifications.
//!
//! A panel says at which edges it wants to be, and how large. The host works out its place, and
//! tells it the size.

use poise_types::{
    LayerAnchor, LayerExclusiveZone, LayerKeyboardInteractivity, LayerMargins, LayerPlane,
    SurfaceId,
};
use smithay::wayland::compositor::{Cacheable, with_states};
use wayland_server::{DataInit, DisplayHandle, Resource, WEnum};

use super::configures::Configures;
use crate::dispatch::{Audience, Call, Global, Host, Interface, OfSurface, Plain, wire};
use crate::{ClientEvent, Clients, LayerEvent, Serial, Surfaces};

/// What the app of a panel wants for it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LayerWish {
    /// 0: as much as there is between the edges that it is at.
    pub size: (i32, i32),
    pub anchor: LayerAnchor,
    pub margins: LayerMargins,
    pub exclusive_zone: LayerExclusiveZone,
    pub keyboard_interactivity: LayerKeyboardInteractivity,
    pub layer: LayerPlane,
}

/// A surface that is a panel.
#[derive(Debug)]
pub(crate) struct Layer {
    object: wire::ZwlrLayerSurfaceV1,
    /// As of its last commit.
    wish: LayerWish,
    sizes: Configures<(u32, u32)>,
    /// Its app committed it, and can be told a size.
    ready: bool,
}

/// Changes with the commit of the surface. The copy has those until #292.
#[derive(Debug, Clone, Copy, Default)]
struct Said {
    wish: LayerWish,
    /// The last size that was answered.
    acked: Option<Serial>,
}

impl Cacheable for Said {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _: &DisplayHandle) {
        *into = self;
    }
}

impl<H> Clients<H> {
    /// What the app of the panel `surface` wants for it, as of its last commit. `None`: it is no
    /// panel.
    #[must_use]
    pub fn layer_wish(&self, surface: SurfaceId) -> Option<LayerWish> {
        Some(self.surfaces.layer(surface)?.wish)
    }

    /// A commit of `surface` counts now. Returns whether it is a panel that wants a place, or
    /// another one than before. Until #292, where the commits come here too.
    pub fn layer_committed(&mut self, surface: SurfaceId) -> bool {
        let Some((object, kept)) = self.surfaces.object_and_kept(surface) else {
            return false;
        };
        let Some(layer) = &mut kept.layer else {
            return false;
        };
        let said = with_states(object, |states| {
            *states.cached_state.get::<Said>().current()
        });
        if let Some(serial) = said.acked {
            layer.sizes.draw(serial);
        }
        layer.ready = true;
        let before = std::mem::replace(&mut layer.wish, said.wish);
        before != said.wish || !layer.sizes.started()
    }

    /// The panel `surface` has this size. Its app is told if it does not know.
    pub fn resize_layer(&mut self, surface: SurfaceId, size: (u32, u32)) {
        let kept = self.surfaces.kept(surface);
        let Some(layer) = kept.and_then(|k| k.layer.as_mut()) else {
            return;
        };
        *layer.sizes.plan() = size;
        // One that is not ready hears of it after its first commit.
        if layer.ready && layer.sizes.is_news() {
            let serial = Serial::next();
            layer.sizes.send(serial);
            layer.object.configure(serial.raw(), size.0, size.1);
        }
    }

    /// The screen of the panel `surface` is gone, and it shows nowhere any more. It is a panel
    /// until its app destroys it.
    pub fn close_layer(&mut self, surface: SurfaceId) {
        if let Some(layer) = self.surfaces.layer(surface) {
            layer.object.closed();
        }
    }
}

impl Surfaces {
    fn layer(&self, surface: SurfaceId) -> Option<&Layer> {
        self.look(surface)?.layer.as_ref()
    }

    fn say(&self, surface: SurfaceId, change: impl FnOnce(&mut Said)) {
        if let Some(object) = self.object(surface) {
            with_states(object, |states| {
                change(states.cached_state.get::<Said>().pending());
            });
        }
    }
}

const fn plane(layer: WEnum<wire::zwlr_layer_shell_v1::Layer>) -> Option<LayerPlane> {
    use wire::zwlr_layer_shell_v1::Layer;
    match layer {
        WEnum::Value(Layer::Background) => Some(LayerPlane::Background),
        WEnum::Value(Layer::Bottom) => Some(LayerPlane::Bottom),
        WEnum::Value(Layer::Top) => Some(LayerPlane::Top),
        WEnum::Value(Layer::Overlay) => Some(LayerPlane::Overlay),
        _ => None,
    }
}

impl Global for wire::ZwlrLayerShellV1 {
    const VERSION: u32 = 4;
    // A panel over everything that has the keyboard could pass for the lock screen.
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Interface for wire::ZwlrLayerShellV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwlr_layer_shell_v1::{Error, Request};
        let Request::GetLayerSurface {
            id,
            surface: object,
            output,
            layer,
            namespace,
        } = request
        else {
            return None;
        };
        let Some(layer) = plane(layer) else {
            call.object
                .post_error(Error::InvalidLayer, "there is no such layer");
            return None;
        };
        let screen = output.and_then(|o| call.clients.screen(&o));
        let (surface, kept) = call.clients.surfaces.entry(&object);
        if kept.layer.is_some() {
            call.object
                .post_error(Error::Role, "the surface is a layer surface already");
            return None;
        }
        let wish = LayerWish {
            layer,
            ..LayerWish::default()
        };
        // Nothing stays of a panel that it was before.
        with_states(&object, |states| {
            let said = Said { wish, acked: None };
            let mut cached = states.cached_state.get::<Said>();
            *cached.pending() = said;
            *cached.current() = said;
        });
        kept.layer = Some(Layer {
            object: new.init(id, surface),
            wish,
            sizes: Configures::default(),
            ready: false,
        });
        let event = LayerEvent::Opened {
            surface,
            screen,
            layer,
            namespace,
        };
        Some(event.into())
    }
}

impl Interface for wire::ZwlrLayerSurfaceV1 {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwlr_layer_shell_v1::Error as ShellError;
        use wire::zwlr_layer_surface_v1::{Error, KeyboardInteractivity as Keys, Request};
        let surface = *call.data;
        let surfaces = &mut call.clients.surfaces;
        // The app may have destroyed the surface first.
        let layer = surfaces.kept(surface)?.layer.as_mut()?;
        match request {
            Request::SetSize { width, height } => {
                let size = (width as i32, height as i32);
                surfaces.say(surface, |said| said.wish.size = size);
            }
            Request::SetAnchor { anchor } => {
                let WEnum::Value(anchor) = anchor else {
                    call.object
                        .post_error(Error::InvalidAnchor, "there is no such edge");
                    return None;
                };
                let anchor = LayerAnchor(anchor.bits());
                surfaces.say(surface, |said| said.wish.anchor = anchor);
            }
            Request::SetExclusiveZone { zone } => {
                let zone = match zone {
                    1.. => LayerExclusiveZone::Exclusive(zone as f32),
                    0 => LayerExclusiveZone::Neutral,
                    _ => LayerExclusiveZone::DontCare,
                };
                surfaces.say(surface, |said| said.wish.exclusive_zone = zone);
            }
            Request::SetMargin {
                top,
                right,
                bottom,
                left,
            } => {
                let margins = LayerMargins {
                    top: top as f32,
                    right: right as f32,
                    bottom: bottom as f32,
                    left: left as f32,
                };
                surfaces.say(surface, |said| said.wish.margins = margins);
            }
            Request::SetKeyboardInteractivity {
                keyboard_interactivity,
            } => {
                let keys = match keyboard_interactivity {
                    WEnum::Value(Keys::None) => LayerKeyboardInteractivity::None,
                    WEnum::Value(Keys::Exclusive) => LayerKeyboardInteractivity::Exclusive,
                    WEnum::Value(Keys::OnDemand) => LayerKeyboardInteractivity::OnDemand,
                    _ => {
                        call.object.post_error(
                            Error::InvalidKeyboardInteractivity,
                            "there is no such way to get the keyboard",
                        );
                        return None;
                    }
                };
                surfaces.say(surface, |said| said.wish.keyboard_interactivity = keys);
            }
            Request::SetLayer { layer } => {
                let Some(layer) = plane(layer) else {
                    call.object
                        .post_error(ShellError::InvalidLayer, "there is no such layer");
                    return None;
                };
                surfaces.say(surface, |said| said.wish.layer = layer);
            }
            Request::AckConfigure { serial } => {
                // An answer to what was never asked is let through.
                if let Some(serial) = Serial::new(serial)
                    && layer.sizes.ack(serial)
                {
                    surfaces.say(surface, |said| said.acked = Some(serial));
                }
            }
            Request::GetPopup { popup } => {
                let parent = surface;
                return Some(LayerEvent::Popup { parent, popup }.into());
            }
            _ => {}
        }
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        if let Some(kept) = clients.surfaces.kept(*surface) {
            kept.layer = None;
        }
        Some(LayerEvent::Closed { surface: *surface }.into())
    }
}
