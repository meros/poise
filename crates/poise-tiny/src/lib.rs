//! A very small compositor of Poise's parts, in memory. It is for tests only and not in the package.
//!
//! It is the second user of `poise-wayland`: what it has to write itself, or has to know of the order of calls,
//! shows what is on the wrong side of a border. So its size is the measure, and it gets no features
//! (<https://github.com/meros/poise/issues/433>).
//!
//! Windows lie one above the other, the one under the pointer gets the keys, and a picture is a copy of
//! pixels. There are no panels, no effects and no settings.
//!
//! ```text
//!   Server::serve   reads what the apps say     host.rs     surfaces.rs
//!   Tiny::…         what the user does          desk.rs
//!   Tiny::draw      a frame for every screen    draw.rs
//! ```

mod desk;
mod draw;
mod host;
mod surfaces;

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use poise_types::SurfaceId;
use poise_wayland::{ClientId, Clients, KeyModifiers, KeyboardId, Offer, ScreenInfo};
use smithay::input::pointer::PointerHandle;
use smithay::input::{Seat, SeatState};
use smithay::wayland::compositor::CompositorState;
use smithay::wayland::shm::ShmState;
use wayland_server::Display;
use xkbcommon::xkb;

use surfaces::{AppData, Picture};

/// What it offers, next to what the copy of Smithay has: surfaces and pictures in memory.
pub const OFFERS: [Offer; 8] = [
    Offer::WlDataDeviceManager,
    Offer::WlSeat,
    Offer::WpFractionalScaleManagerV1,
    Offer::XdgWmBase,
    Offer::XdgWmDialogV1,
    Offer::ZwpPrimarySelectionDeviceManagerV1,
    Offer::ZxdgDecorationManagerV1,
    Offer::ZxdgOutputManagerV1,
];

/// A screen, and what it shows.
#[derive(Debug)]
pub struct Screen {
    pub info: ScreenInfo,
    /// Line by line, as `0xffRRGGBB`.
    pub pixels: Vec<u32>,
}

/// A window or a menu that shows something.
#[derive(Debug, Clone, Copy)]
struct Shown {
    surface: SurfaceId,
    /// Where its window geometry is, on the screens.
    at: (i32, i32),
    /// It goes when the user presses somewhere else.
    grabs: bool,
}

/// The state of the compositor.
pub struct Tiny {
    pub clients: Clients<Self>,
    pub screens: Vec<Screen>,
    /// From the bottom up.
    shown: Vec<Shown>,
    pictures: HashMap<SurfaceId, Picture>,
    pointer_at: (f64, f64),
    /// What is on the screens is not what it should be.
    dirty: bool,
    now_ms: u64,
    compositor: CompositorState,
    shm: ShmState,
    seats: SeatState<Self>,
    // The pointer goes with it.
    _seat: Seat<Self>,
    pointer: PointerHandle<Self>,
    keys: xkb::State,
}

/// [`Tiny`] and its connections to the apps.
pub struct Server {
    display: Display<Tiny>,
    pub tiny: Tiny,
}

impl Server {
    #[must_use]
    pub fn new() -> Self {
        let display = Display::new().expect("a display");
        let handle = display.handle();
        let mut seats = SeatState::new();
        let mut seat = seats.new_seat("seat0");
        // The names are empty: what xkb has without settings.
        let (context, flags) = (xkb::Context::new(0), xkb::KEYMAP_COMPILE_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_names(&context, "", "", "", "", None, flags);
        let keymap = keymap.expect("the keymap");
        let mut clients = Clients::new(&handle, &OFFERS);
        clients.set_repeat(40, 200);
        let text = keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        clients.set_keymap(KeyboardId::SEAT, &text, KeyModifiers::default());
        let tiny = Tiny {
            clients,
            screens: Vec::new(),
            shown: Vec::new(),
            pictures: HashMap::new(),
            pointer_at: (0.0, 0.0),
            dirty: false,
            now_ms: 0,
            compositor: CompositorState::new::<Tiny>(&handle),
            shm: ShmState::new::<Tiny>(&handle, []),
            seats,
            pointer: seat.add_pointer(),
            keys: xkb::State::new(&keymap),
            _seat: seat,
        };
        Self { display, tiny }
    }

    /// An app is at the other end of `socket`.
    pub fn connect(&mut self, socket: UnixStream) -> io::Result<ClientId> {
        let mut handle = self.display.handle();
        let client = handle.insert_client(socket, Arc::new(AppData::default()))?;
        Ok(client.id())
    }

    /// Read all that the apps have said, and answer. It waits for nothing. `now_ms` is the time, which only rises.
    pub fn serve(&mut self, now_ms: u64) -> io::Result<()> {
        self.tiny.now_ms = now_ms;
        self.display.dispatch_clients(&mut self.tiny)?;
        self.display.flush_clients()
    }
}

/// Can be read when an app said something.
impl AsFd for Server {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.display.as_fd()
    }
}
