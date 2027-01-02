//! Which protocol objects there are, and the one way from the Wayland library to each of them.
//!
//! The library asks that the host itself handle every interface. [`delegate!`](crate::delegate)
//! writes that for the host, once for all of them, and hands what comes to the functions at the end of this
//! file. Only here is an event handed to the host.

use wayland_server::backend::{GlobalId, InvalidId};
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::{Client, DataInit, DisplayHandle, New, Resource};

use crate::{ClientEvent, ClientHost, Clients};

/// The data of an object that needs none.
pub type Plain = ();
/// The data of an object that belongs to a surface. The surface may be gone before it.
pub type OfSurface = poise_types::SurfaceId;
/// The data of an object that belongs to a screen, and of its global. The screen may be gone before it.
pub type OfScreen = poise_types::OutputId;
/// The data of an object that belongs to a window. The window may be gone before it.
pub type OfWindow = poise_types::WindowId;

/// What the Wayland library keeps with an object: its [`Interface::Data`].
///
/// The library asks for a type of this crate. With one for all, the two `impl`s that hand on its calls are
/// written once, and no list of the objects is needed. In the release after 0.31 they are of this type and
/// not of the host: then they move from [`delegate!`](crate::delegate) to here, and so does what is in [`Host`].
#[derive(Debug)]
pub struct Of<I: Interface>(pub I::Data);

/// A [`ClientHost`] that handles every interface of this crate. [`delegate!`](crate::delegate) makes one.
///
/// What is in it needs to know that the host handles *every* interface, which only its own crate knows.
pub trait Host: ClientHost {
    /// Make the object that an app asks for with `id`. Each has to be made, or the library panics.
    fn init<I: Interface>(new: &mut DataInit<'_, Self>, id: New<I>, data: I::Data) -> I;

    /// Make an object that the app did not ask for. An error: the app is gone.
    fn create<I: Interface>(
        client: &Client,
        display: &DisplayHandle,
        version: u32,
        data: I::Data,
    ) -> Result<I, InvalidId>;

    fn announce<I: Global>(display: &DisplayHandle) -> GlobalId;

    /// Each screen has a global of its own.
    fn announce_screen(display: &DisplayHandle, version: u32, screen: OfScreen) -> GlobalId;
}

/// Hands the requests of all protocols of this crate to the [`Clients`](crate::Clients) of a
/// [`ClientHost`](crate::ClientHost).
#[macro_export]
macro_rules! delegate {
    ($host:ty) => {
        const _: () = {
            use $crate::dispatch::{self, Audience, Global, Interface, Of, OfScreen};
            use $crate::wayland_server::backend::{ClientId, GlobalId, InvalidId};
            use $crate::wayland_server::protocol::wl_output::WlOutput;
            use $crate::wayland_server::{
                Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New,
            };

            impl<I: Interface> Dispatch<I, Of<I>> for $host {
                fn request(
                    host: &mut Self,
                    client: &Client,
                    object: &I,
                    request: I::Request,
                    data: &Of<I>,
                    _: &DisplayHandle,
                    new: &mut DataInit<'_, Self>,
                ) {
                    dispatch::request(host, client, object, request, data, new);
                }

                fn destroyed(host: &mut Self, _: ClientId, object: &I, data: &Of<I>) {
                    dispatch::gone(host, object, data);
                }
            }

            impl<I: Global> GlobalDispatch<I, Audience> for $host {
                fn bind(
                    host: &mut Self,
                    _: &DisplayHandle,
                    _: &Client,
                    object: New<I>,
                    _: &Audience,
                    new: &mut DataInit<'_, Self>,
                ) {
                    dispatch::bind(host, object, new);
                }

                fn can_view(client: Client, audience: &Audience) -> bool {
                    audience.has::<Self>(&client)
                }
            }

            impl GlobalDispatch<WlOutput, Of<WlOutput>> for $host {
                fn bind(
                    host: &mut Self,
                    _: &DisplayHandle,
                    client: &Client,
                    object: New<WlOutput>,
                    screen: &Of<WlOutput>,
                    new: &mut DataInit<'_, Self>,
                ) {
                    dispatch::bind_screen(host, client, object, screen, new);
                }
            }

            impl dispatch::Host for $host {
                fn init<I: Interface>(
                    new: &mut DataInit<'_, Self>,
                    id: New<I>,
                    data: I::Data,
                ) -> I {
                    new.init(id, Of::<I>(data))
                }

                fn create<I: Interface>(
                    client: &Client,
                    display: &DisplayHandle,
                    version: u32,
                    data: I::Data,
                ) -> Result<I, InvalidId> {
                    client.create_resource::<I, Of<I>, Self>(display, version, Of(data))
                }

                fn announce<I: Global>(display: &DisplayHandle) -> GlobalId {
                    display.create_global::<Self, I, Audience>(I::VERSION, I::AUDIENCE)
                }

                fn announce_screen(
                    display: &DisplayHandle,
                    version: u32,
                    screen: OfScreen,
                ) -> GlobalId {
                    display.create_global::<Self, WlOutput, Of<WlOutput>>(version, Of(screen))
                }
            }
        };
    };
}

/// One kind of protocol object: what its requests do.
///
/// `H` appears only here, at the border: what a protocol keeps, and what it works out, knows of no
/// host.
pub trait Interface: Resource + 'static {
    /// What stays the same as long as the object lives.
    type Data: Send + Sync + 'static;

    /// The app sent `request`. What is returned is handed to the host next.
    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent>;

    /// Until #290: what the host still has to do itself. Returns what is left for [`Self::request`].
    fn for_host<H: Host>(
        _host: &mut H,
        _client: &Client,
        request: Self::Request,
        _new: &mut DataInit<'_, H>,
    ) -> Option<Self::Request> {
        Some(request)
    }

    /// Its data. `None`: an object of an app that is gone, or one that this crate did not make.
    fn own_data(&self) -> Option<&Self::Data> {
        Some(&self.data::<Of<Self>>()?.0)
    }

    /// The object is gone: destroyed, or its app is. Called once for each.
    fn gone<H: Host>(
        _clients: &mut Clients<H>,
        _object: &Self,
        _data: &Self::Data,
    ) -> Option<ClientEvent> {
        None
    }
}

/// An interface that apps find by themselves.
pub trait Global: Interface<Data = Plain> {
    /// The newest version that Poise speaks. A live switch counts on it not going down.
    const VERSION: u32;

    /// Who may see it.
    const AUDIENCE: Audience = Audience::All;

    /// An app has it now.
    fn bound<H: Host>(_clients: &mut Clients<H>, _object: &Self) {}
}

/// A request, and what there is to answer it with.
pub struct Call<'a, I: Interface, H> {
    pub clients: &'a mut Clients<H>,
    pub now_ms: u64,
    pub client: &'a Client,
    pub object: &'a I,
    pub data: &'a I::Data,
}

/// Which apps see a global.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    All,
    /// Those that [`ClientHost::trusts`]: no app in a sandbox.
    Trusted,
}

impl Audience {
    /// Whether `client` is among them.
    pub fn has<H: ClientHost>(self, client: &Client) -> bool {
        match self {
            Self::All => true,
            Self::Trusted => H::trusts(client),
        }
    }
}

/// Where every request arrives.
#[inline]
pub fn request<I: Interface, H: Host>(
    host: &mut H,
    client: &Client,
    object: &I,
    request: I::Request,
    data: &Of<I>,
    new: &mut DataInit<'_, H>,
) {
    let Some(request) = I::for_host(host, client, request, new) else {
        return;
    };
    let now_ms = host.now_ms();
    let call = Call {
        clients: host.clients(),
        now_ms,
        client,
        object,
        data: &data.0,
    };
    if let Some(event) = I::request(call, request, new) {
        host.client_event(event);
    }
}

/// Where every end of an object arrives.
#[inline]
pub fn gone<I: Interface, H: Host>(host: &mut H, object: &I, data: &Of<I>) {
    if let Some(event) = I::gone(host.clients(), object, &data.0) {
        host.client_event(event);
    }
}

/// An app has a global now.
#[inline]
pub fn bind<I: Global, H: Host>(host: &mut H, object: New<I>, new: &mut DataInit<'_, H>) {
    let object = H::init(new, object, ());
    I::bound(host.clients(), &object);
}

/// The same for that of a screen.
#[inline]
pub fn bind_screen<H: Host>(
    host: &mut H,
    client: &Client,
    object: New<WlOutput>,
    screen: &Of<WlOutput>,
    new: &mut DataInit<'_, H>,
) {
    let object = H::init(new, object, screen.0);
    host.clients().bound_screen(client, object, screen.0);
}
