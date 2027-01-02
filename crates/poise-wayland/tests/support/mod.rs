//! [`TestHost`], which has the [`Clients`] in place of Poise and writes down what it hears, and
//! [`Desk`], which runs it and the apps.

use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

use fussy::client::RawClient;
use poise_math::ColorDescription;
use poise_types::{OutputId, OutputModeInfo, OutputTransform, SurfaceId};
use poise_wayland::{
    ClientEvent, ClientHost, Clients, Head, HeadState, NewPicture, Offer, ScreenInfo,
};
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes,
    add_pre_commit_hook, with_states,
};
use wayland_server::backend::{ClientData, ClientId};
use wayland_server::protocol::wl_buffer::WlBuffer;
use wayland_server::protocol::wl_pointer::WlPointer;
use wayland_server::protocol::wl_seat::{self, WlSeat};
use wayland_server::protocol::wl_shm::{self, WlShm};
use wayland_server::protocol::wl_shm_pool::{self, WlShmPool};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, Resource,
};

pub struct TestHost {
    pub clients: Clients<Self>,
    pub heard: Vec<ClientEvent>,
    /// What time it is, until a test says otherwise.
    pub now: u64,
    /// Panels that want a place, in the order of their commits.
    pub new_wishes: Vec<SurfaceId>,
    /// How large the pictures of all buffers are.
    pub picture: (u32, u32),
    compositor: CompositorState,
}

/// So that [`Clients`] of it can be printed, for [`Desk::is_as_new`].
impl std::fmt::Debug for TestHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TestHost")
    }
}

impl ClientHost for TestHost {
    fn clients(&mut self) -> &mut Clients<Self> {
        &mut self.clients
    }

    fn now_ms(&self) -> u64 {
        self.now
    }

    fn trusts(client: &Client) -> bool {
        !client.get_data::<AppData>().expect("AppData").sandboxed
    }

    fn client_event(&mut self, event: ClientEvent) {
        self.heard.push(event);
    }
}

poise_wayland::delegate!(TestHost);

// Until #292: the copy of Smithay has the surfaces.

#[derive(Default)]
struct AppData {
    surfaces: CompositorClientState,
    sandboxed: bool,
}

impl ClientData for AppData {}

impl CompositorHandler for TestHost {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<AppData>().expect("AppData").surfaces
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, |host, _, surface| {
            let Some(id) = host.clients.surfaces.id(surface) else {
                return;
            };
            host.clients.check_lock_surface(id, |surface| {
                with_states(surface, |states| {
                    let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                    match attributes.pending().buffer {
                        None => NewPicture::Same,
                        Some(BufferAssignment::Removed) => NewPicture::Empty,
                        Some(BufferAssignment::NewBuffer(_)) => {
                            NewPicture::Sized(Some(host.picture))
                        }
                    }
                })
            });
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        if let Some(surface) = self.clients.surfaces.id(surface) {
            self.clients.shell_committed(surface);
            if self.clients.layer_committed(surface) {
                self.new_wishes.push(surface);
            }
        }
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.clients.surfaces.forget(&surface.id());
    }
}

smithay::delegate_compositor!(TestHost);

// Until #290 and #291: a seat and buffers that an app can name. Nothing here looks at them.

/// Objects of these can be there. Each request that makes another object says which.
macro_rules! stubs {
    ($($object:ty $(, $request:pat => $new:expr)*;)*) => {
        $(
            impl Dispatch<$object, ()> for TestHost {
                fn request(
                    _: &mut Self,
                    _: &Client,
                    _: &$object,
                    request: <$object as Resource>::Request,
                    (): &(),
                    _: &DisplayHandle,
                    init: &mut DataInit<'_, Self>,
                ) {
                    match request {
                        $($request => {
                            init.init($new, ());
                        })*
                        _ => {
                            let _ = init;
                        }
                    }
                }
            }
        )*
    };
}

stubs! {
    WlSeat, wl_seat::Request::GetPointer { id } => id;
    WlPointer;
    WlShm, wl_shm::Request::CreatePool { id, .. } => id;
    WlShmPool, wl_shm_pool::Request::CreateBuffer { id, .. } => id;
    WlBuffer;
}

macro_rules! stub_globals {
    ($($global:ty),*) => {
        $(
            impl GlobalDispatch<$global, ()> for TestHost {
                fn bind(
                    _: &mut Self,
                    _: &DisplayHandle,
                    _: &Client,
                    object: New<$global>,
                    (): &(),
                    init: &mut DataInit<'_, Self>,
                ) {
                    init.init(object, ());
                }
            }
        )*
    };
}

stub_globals!(WlSeat, WlShm);

/// The ways to take three things away: each of them first, and each second.
pub const fn orders() -> [[usize; 3]; 6] {
    [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ]
}

/// A screen of 1000 x 500 at the left, with ramps of 4 entries.
pub fn screen(id: u64) -> ScreenInfo {
    ScreenInfo {
        id: OutputId(id),
        name: format!("S-{id}"),
        make: "Make".into(),
        model: "Model".into(),
        size_mm: (300, 200),
        size: (1000, 500),
        refresh_mhz: 60_000,
        place: (0, 0),
        scale: 1.0,
        transform: OutputTransform::Normal,
        colors: ColorDescription::srgb(),
        gamma_size: 4,
        lit: true,
    }
}

/// The head of [`screen`] with the same number. It has two modes.
pub fn head(id: u64) -> Head {
    let mode = |width, refresh_mhz, preferred| OutputModeInfo {
        width,
        height: 500,
        refresh_mhz,
        preferred,
    };
    let best = mode(1000, 60_000, true);
    Head {
        name: format!("S-{id}"),
        description: format!("Make Model (S-{id})"),
        make: "Make".into(),
        model: "Model".into(),
        serial: "7".into(),
        size_mm: (300, 200),
        modes: vec![best, mode(800, 50_000, false)],
        screen: Some(OutputId(id)),
        state: HeadState {
            mode: Some(best),
            place: (0, 0),
            transform: OutputTransform::Normal,
            scale: 1.0,
            adaptive_sync: false,
        },
    }
}

/// A server with its host. Everything happens when a test asks for it.
pub struct Desk {
    display: Display<TestHost>,
    pub host: TestHost,
    last_app: Option<ClientId>,
}

impl Desk {
    pub fn new() -> Self {
        let desk = Self::offering(Offer::ALL);
        desk.seat();
        desk
    }

    /// Apps have a seat to name from now on.
    pub fn seat(&self) {
        let handle = self.display.handle();
        handle.create_global::<TestHost, WlSeat, ()>(5, ());
    }

    /// A server with `offers`, pictures in memory and no seat.
    pub fn offering(offers: &[Offer]) -> Self {
        let display = Display::new().expect("display");
        let handle = display.handle();
        handle.create_global::<TestHost, WlShm, ()>(1, ());
        let host = TestHost {
            clients: Clients::new(&handle, offers),
            heard: Vec::new(),
            now: 0,
            new_wishes: Vec::new(),
            picture: (1000, 500),
            compositor: CompositorState::new::<TestHost>(&handle),
        };
        Self {
            display,
            host,
            last_app: None,
        }
    }

    /// An app that is connected and knows the globals.
    pub fn app(&mut self) -> RawClient {
        self.connect(AppData::default())
    }

    /// The same for an app in a sandbox.
    pub fn sandboxed_app(&mut self) -> RawClient {
        self.connect(AppData {
            sandboxed: true,
            ..AppData::default()
        })
    }

    fn connect(&mut self, data: AppData) -> RawClient {
        let (ours, theirs) = UnixStream::pair().expect("sockets");
        let client = self
            .display
            .handle()
            .insert_client(ours, Arc::new(data))
            .expect("client");
        self.last_app = Some(client.id());
        let mut app = RawClient::on(theirs);
        self.roundtrip(&mut app);
        app
    }

    /// These are the screens now.
    pub fn screens(&mut self, now: &[ScreenInfo]) {
        self.host.clients.set_screens(now.to_vec(), self.host.now);
    }

    /// The server reads what has arrived, and sends its answers.
    pub fn serve(&mut self) {
        self.display
            .dispatch_clients(&mut self.host)
            .expect("dispatch");
        self.host.clients.finish_requests();
        self.display.flush_clients().expect("flush");
    }

    /// Everything that `app` said is handled, and it has read the answers. `false`: it was
    /// disconnected.
    pub fn try_roundtrip(&mut self, app: &mut RawClient) -> bool {
        let done = app.call(1, "sync", vec![]);
        for _ in 0..100_000 {
            app.flush();
            self.serve();
            app.pump(Duration::ZERO);
            if app.count(done, "done") > 0 {
                return true;
            }
            if app.closed {
                return false;
            }
        }
        panic!("the server does not answer");
    }

    #[track_caller]
    pub fn roundtrip(&mut self, app: &mut RawClient) {
        assert!(self.try_roundtrip(app), "disconnected: {:?}", app.error);
    }

    /// `app` made a mistake, and was told `error` of that object before it was disconnected.
    #[track_caller]
    pub fn refuses(&mut self, app: &mut RawClient, error: &str) {
        assert!(!self.try_roundtrip(app), "{error}: it goes on");
        let told = app.error.as_deref().unwrap_or("nothing");
        assert!(told.starts_with(error), "told {told}, not {error}");
    }

    /// How the server calls the connection of the app that connected last.
    pub fn last_app(&self) -> ClientId {
        self.last_app.clone().expect("an app")
    }

    /// `app` ends without a word, as in a crash.
    pub fn crash(&mut self, app: RawClient) {
        drop(app);
        self.serve();
    }

    /// The number of the surface that `app` calls `surface`.
    pub fn number(&mut self, app: &ClientId, surface: u32) -> SurfaceId {
        let display = self.display.handle();
        let (backend, kind) = (display.backend_handle(), WlSurface::interface());
        let object = backend.object_for_protocol_id(app.clone(), kind, surface);
        let object = WlSurface::from_id(&display, object.expect("connected"));
        self.host.clients.surfaces.name(&object.expect("a surface"))
    }

    /// The number of the one surface that there is.
    #[track_caller]
    pub fn only_surface(&self) -> SurfaceId {
        let all: Vec<_> = self.host.clients.surfaces.ids().collect();
        assert_eq!(all.len(), 1, "{all:?}");
        all[0]
    }

    /// What the host heard since the last time.
    pub fn heard(&mut self) -> Vec<ClientEvent> {
        std::mem::take(&mut self.host.heard)
    }

    /// Nothing is kept of any app: all state is as at the start, for every protocol.
    #[track_caller]
    pub fn is_as_new(&self) {
        assert_eq!(self.state(), Self::new().state());
    }

    /// All that is kept, but for the numbers that only rise.
    pub fn state(&self) -> String {
        let all = format!("{:#?}", self.host.clients);
        let kept = all.lines().filter(|l| !l.trim().starts_with("last:"));
        kept.collect::<Vec<_>>().join("\n")
    }
}
