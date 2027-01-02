//! One app and the compositor in one thread, to count what the compositor does for a step. `cost.rs` counts
//! memory, and the scene `tiny` of `just baseline` the instructions too.

use std::os::unix::net::UnixStream;
use std::time::Duration;

use fussy::client::{A, RawClient};
use poise_math::ColorDescription;
use poise_tiny::Server;
use poise_types::{OutputId, OutputTransform};
use poise_wayland::ScreenInfo;

/// A screen of 1280 x 720.
pub fn screen(id: u64) -> ScreenInfo {
    ScreenInfo {
        id: OutputId(id),
        name: format!("T-{id}"),
        make: "Make".into(),
        model: "Model".into(),
        size_mm: (300, 200),
        size: (1280, 720),
        refresh_mhz: 60_000,
        place: (0, 0),
        scale: 1.0,
        transform: OutputTransform::Normal,
        colors: ColorDescription::srgb(),
        gamma_size: 0,
        lit: true,
    }
}

pub struct Rounds {
    server: Server,
    app: RawClient,
    surface: u32,
    buffer: u32,
    round: u32,
}

impl Rounds {
    /// An app with a window of 200 x 100 and a pointer.
    pub fn new() -> Self {
        let mut server = Server::new();
        server.tiny.set_screens(vec![screen(1)]);
        let (ours, theirs) = UnixStream::pair().expect("sockets");
        server.connect(ours).expect("an app");
        let mut app = RawClient::on(theirs);
        let mut turn = |app: &mut RawClient| {
            app.flush();
            server.serve(0).expect("serve");
            app.pump(Duration::ZERO);
        };
        turn(&mut app);
        let seat = app.global("wl_seat");
        app.call(seat, "get_pointer", vec![]);
        let shell = app.global("xdg_wm_base");
        let surface = app.surface();
        let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        app.call(xdg, "get_toplevel", vec![]);
        app.call(surface, "commit", vec![]);
        turn(&mut app);
        let buffer = app.draw(surface, 200, 100, 0xffff_0000);
        turn(&mut app);
        Self {
            server,
            app,
            surface,
            buffer,
            round: 0,
        }
    }

    /// The app commits a picture, and a frame is drawn. `watch` hears when the compositor starts (`true`) and ends.
    pub fn commit(&mut self, watch: &mut dyn FnMut(bool)) {
        let picture = vec![A::O(self.buffer), A::I(0), A::I(0)];
        self.app.call(self.surface, "attach", picture);
        self.app.call(self.surface, "commit", vec![]);
        self.app.flush();
        watch(true);
        self.server.serve(0).expect("serve");
        let drew = self.server.tiny.draw();
        self.server.serve(0).expect("serve");
        watch(false);
        assert!(drew);
        self.app.pump(Duration::ZERO);
        self.app.events.clear();
    }

    /// The pointer moves over the window.
    pub fn motion(&mut self, watch: &mut dyn FnMut(bool)) {
        self.round += 1;
        let x = f64::from(10 + self.round % 50);
        watch(true);
        self.server.tiny.move_pointer(x, 10.0);
        self.server.serve(0).expect("serve");
        watch(false);
        self.app.pump(Duration::ZERO);
        assert!(!self.app.events.is_empty());
        self.app.events.clear();
    }
}
