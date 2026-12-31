//! Subsurfaces lie in the order that the app gives them, above and below their parent, from the
//! parent's commit on. What is on top gets the pointer.

use poise_harness::HeadlessCompositor;
use poise_harness::capture::CaptureClient;
use poise_harness::common::{flat_config, run};
use poise_harness::input_client::InputTestClient;
use poise_harness::raw_client::{A, RawClient};
use poise_render::{RendererPreference, RgbaFrame};
use wayland_client::protocol::wl_shm::Format;

const RED: u32 = 0xffd0_0000;
const GREEN: u32 = 0xff00_d000;
const BLUE: u32 = 0xff00_00d0;
const CLEAR: u32 = 0;

struct Desk {
    comp: HeadlessCompositor,
    app: RawClient,
    window: u32,
    pointer: u32,
    hand: InputTestClient,
}

struct Part {
    surface: u32,
    role: u32,
}

/// A window that lets through what is below it, with corners of `radius`.
fn desk(renderer: RendererPreference, radius: f32) -> Desk {
    let mut config = flat_config();
    config.appearance.corner_radius = radius;
    let comp = HeadlessCompositor::start_with_renderer(320, 180, config, renderer);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let window = app.window("parts").surface;
    app.draw(window, 320, 180, CLEAR);
    let seat = app.global("wl_seat");
    let pointer = app.call(seat, "get_pointer", vec![]);
    app.roundtrip();
    let mut hand = InputTestClient::connect(&comp.wayland_socket);
    hand.create_virtual_pointer();
    run(&comp, "poise_motion_abs 150 90");
    Desk {
        comp,
        app,
        window,
        pointer,
        hand,
    }
}

fn middle(picture: &RgbaFrame) -> u32 {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let at = (h / 2 * w + w / 2 - 10) * 4;
    let p = &picture.data[at..at + 3];
    let near = |c: u8| if c > 150 { 0xd0 } else { 0 };
    0xff00_0000 | near(p[0]) << 16 | near(p[1]) << 8 | near(p[2])
}

impl Desk {
    /// A part as large as the window, in one colour.
    fn part(&mut self, of: u32, argb: u32) -> Part {
        let manager = self.app.global("wl_subcompositor");
        let surface = self.app.surface();
        let args = vec![A::O(surface), A::O(of)];
        let role = self.app.call(manager, "get_subsurface", args);
        self.app.call(role, "set_desync", vec![]);
        self.app.draw(surface, 320, 180, argb);
        self.commit(of);
        Part { surface, role }
    }

    fn place(&mut self, part: &Part, how: &str, sibling: u32) {
        self.app.call(part.role, how, vec![A::O(sibling)]);
    }

    fn commit(&mut self, surface: u32) {
        self.app.call(surface, "commit", vec![]);
    }

    /// On the screen, in the picture of the window that a call shares, and under the pointer.
    #[track_caller]
    fn on_top(&mut self, surface: u32, argb: u32, why: &str) {
        self.app.roundtrip();
        self.comp.tick_ms(500.0);
        self.app.roundtrip();
        assert_eq!(middle(&self.comp.capture()), argb, "{why}: on the screen");
        let mut taker = CaptureClient::connect(&self.comp.wayland_socket);
        let session = taker.ext_toplevel_session("parts");
        let shared = taker.capture_ext(&session, Format::Argb8888);
        let shared = shared.expect("a picture").0;
        assert_eq!(middle(&shared), argb, "{why}: shared");
        let entered = self.app.expect(self.pointer, "enter").word(1);
        assert_eq!(entered, surface, "{why}: under the pointer");
        let _ = &self.hand;
    }
}

fn with_all(test: impl Fn(Desk)) {
    for renderer in [RendererPreference::Gles, RendererPreference::Vulkan] {
        for radius in [0.0, 12.0] {
            test(desk(renderer, radius));
        }
    }
}

#[test]
fn siblings_lie_as_the_app_says() {
    with_all(|mut desk| {
        let window = desk.window;
        let red = desk.part(window, RED);
        desk.on_top(red.surface, RED, "the first");
        let green = desk.part(window, GREEN);
        desk.on_top(green.surface, GREEN, "a new one");

        desk.place(&red, "place_above", green.surface);
        desk.commit(red.surface);
        desk.commit(green.surface);
        desk.on_top(green.surface, GREEN, "before the parent's commit");
        desk.commit(window);
        desk.on_top(red.surface, RED, "above its sibling");

        desk.place(&red, "place_below", green.surface);
        let blue = desk.part(window, BLUE);
        desk.on_top(blue.surface, BLUE, "one that came with the change");
        desk.place(&blue, "place_below", red.surface);
        desk.commit(window);
        desk.on_top(green.surface, GREEN, "below both");
    });
}

#[test]
fn one_below_its_window_shows_through_it() {
    with_all(|mut desk| {
        let window = desk.window;
        let red = desk.part(window, RED);
        let green = desk.part(window, GREEN);
        desk.place(&green, "place_below", window);
        desk.place(&red, "place_below", green.surface);
        desk.commit(window);
        // The window is clear, but it is there, and gets the pointer.
        desk.on_top(window, GREEN, "below the window");

        // Where the window takes no pointer, what is below it does.
        let compositor = desk.app.global("wl_compositor");
        let nowhere = desk.app.call(compositor, "create_region", vec![]);
        let set = vec![A::O(nowhere)];
        desk.app.call(window, "set_input_region", set);
        desk.commit(window);
        desk.on_top(green.surface, GREEN, "through the window");
        desk.app.call(window, "set_input_region", vec![A::O(0)]);

        desk.app.draw(window, 320, 180, BLUE);
        desk.on_top(window, BLUE, "below a window that is not clear");
        desk.app.draw(window, 320, 180, CLEAR);
        desk.place(&red, "place_above", window);
        desk.commit(window);
        desk.on_top(red.surface, RED, "above it again");
    });
}

#[test]
fn a_part_of_a_part_lies_with_it() {
    with_all(|mut desk| {
        let window = desk.window;
        let red = desk.part(window, RED);
        let inner = desk.part(red.surface, GREEN);
        desk.on_top(inner.surface, GREEN, "above the outer one");
        let blue = desk.part(window, BLUE);
        desk.on_top(blue.surface, BLUE, "above both");
        desk.place(&inner, "place_below", red.surface);
        desk.place(&blue, "place_below", red.surface);
        desk.commit(red.surface);
        desk.commit(window);
        desk.on_top(red.surface, RED, "above its own part");
    });
}
