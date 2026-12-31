//! Where a subsurface is belongs to the state of its parent: it changes with the parent's commit.

use poise_harness::HeadlessCompositor;
use poise_harness::common::{flat_config, run};
use poise_harness::input_client::InputTestClient;
use poise_harness::raw_client::{A, RawClient};

const RED: u32 = 0xffff_0000;
const GREY: u32 = 0xff30_3030;

struct Desk {
    comp: HeadlessCompositor,
    app: RawClient,
    window: u32,
}

struct Part {
    surface: u32,
    role: u32,
}

fn desk() -> Desk {
    let comp = HeadlessCompositor::start_with_gles(320, 180, flat_config(), true);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let window = app.window("parts").surface;
    app.draw(window, 320, 180, GREY);
    app.roundtrip();
    Desk { comp, app, window }
}

impl Desk {
    fn part(&mut self, of: u32, sync: &str) -> Part {
        let manager = self.app.global("wl_subcompositor");
        let surface = self.app.surface();
        let args = vec![A::O(surface), A::O(of)];
        let role = self.app.call(manager, "get_subsurface", args);
        self.app.call(role, sync, vec![]);
        Part { surface, role }
    }

    fn move_to(&mut self, part: &Part, x: i32, y: i32) {
        let at = vec![A::I(x), A::I(y)];
        self.app.call(part.role, "set_position", at);
    }

    fn commit(&mut self, surface: u32) {
        self.app.call(surface, "commit", vec![]);
    }

    /// The upper left corner of what is red, once the app has said all.
    fn red_at(&mut self) -> Option<(usize, usize)> {
        self.app.roundtrip();
        self.comp.tick_ms(500.0);
        let screen = self.comp.capture();
        let mut pixels = screen.data.chunks_exact(4);
        let first = pixels.position(|p| p[0] > 200 && p[1] < 60)?;
        Some((first % screen.width as usize, first / screen.width as usize))
    }
}

#[test]
fn it_moves_with_its_parents_commit_and_not_with_its_own() {
    for sync in ["set_sync", "set_desync"] {
        let mut desk = desk();
        let part = desk.part(desk.window, sync);
        desk.move_to(&part, 10, 10);
        desk.app.draw(part.surface, 40, 40, RED);
        desk.commit(desk.window);
        assert_eq!(desk.red_at(), Some((10, 10)), "{sync}: at first");

        desk.move_to(&part, 60, 20);
        desk.commit(part.surface);
        assert_eq!(desk.red_at(), Some((10, 10)), "{sync}: its own commit");
        desk.commit(desk.window);
        assert_eq!(desk.red_at(), Some((60, 20)), "{sync}: its parent's commit");

        // It has nothing to say itself, and of two places the last one counts.
        desk.move_to(&part, 5, 5);
        desk.move_to(&part, 90, 30);
        desk.commit(desk.window);
        assert_eq!(desk.red_at(), Some((90, 30)), "{sync}: only the parent");
    }
}

#[test]
fn a_part_of_a_part_moves_when_the_outer_ones_state_is_applied() {
    let mut desk = desk();
    let outer = desk.part(desk.window, "set_sync");
    desk.app.draw(outer.surface, 5, 5, GREY);
    let inner = desk.part(outer.surface, "set_desync");
    desk.move_to(&inner, 10, 10);
    desk.app.draw(inner.surface, 40, 40, RED);
    desk.commit(outer.surface);
    desk.commit(desk.window);
    assert_eq!(desk.red_at(), Some((10, 10)));

    desk.move_to(&inner, 30, 20);
    desk.commit(inner.surface);
    desk.commit(desk.window);
    assert_eq!(
        desk.red_at(),
        Some((10, 10)),
        "the outer one did not commit"
    );
    desk.commit(outer.surface);
    assert_eq!(desk.red_at(), Some((10, 10)), "the outer one waits");
    desk.commit(desk.window);
    assert_eq!(desk.red_at(), Some((30, 20)));
}

/// So it does not come up at the parent's corner before it goes to its place.
#[test]
fn a_new_one_shows_with_its_parents_commit() {
    let mut desk = desk();
    let part = desk.part(desk.window, "set_desync");
    desk.move_to(&part, 50, 40);
    desk.app.draw(part.surface, 40, 40, RED);
    assert_eq!(desk.red_at(), None);
    desk.commit(desk.window);
    assert_eq!(desk.red_at(), Some((50, 40)));

    // The same again with a new role object.
    desk.app.call(part.role, "destroy", vec![]);
    desk.commit(desk.window);
    assert_eq!(desk.red_at(), None, "without its role");
    let part = Part {
        role: {
            let manager = desk.app.global("wl_subcompositor");
            let args = vec![A::O(part.surface), A::O(desk.window)];
            desk.app.call(manager, "get_subsurface", args)
        },
        ..part
    };
    desk.app.call(part.role, "set_desync", vec![]);
    desk.app.draw(part.surface, 40, 40, RED);
    assert_eq!(desk.red_at(), None);
    desk.commit(desk.window);
    assert_eq!(desk.red_at(), Some((0, 0)));
}

#[test]
fn a_picture_that_is_not_committed_stays_away() {
    let mut desk = desk();
    let part = desk.part(desk.window, "set_sync");
    desk.commit(desk.window);
    let buffer = desk.app.buffer(40, 40, RED);
    let args = vec![A::O(buffer), A::I(0), A::I(0)];
    desk.app.call(part.surface, "attach", args);
    desk.commit(desk.window);
    assert_eq!(desk.red_at(), None, "its parent's commit");
    desk.commit(part.surface);
    assert_eq!(desk.red_at(), None, "its own commit");
    desk.commit(desk.window);
    assert_eq!(desk.red_at(), Some((0, 0)));
}

/// The pointer stays where it is, and the app hears where that is in the part now, before its next
/// frame.
#[test]
fn a_part_that_moves_under_the_pointer_hears_of_it() {
    let mut desk = desk();
    let part = desk.part(desk.window, "set_sync");
    desk.app.draw(part.surface, 40, 40, RED);
    desk.commit(desk.window);
    let seat = desk.app.global("wl_seat");
    let pointer = desk.app.call(seat, "get_pointer", vec![]);
    let mut hand = InputTestClient::connect(&desk.comp.wayland_socket);
    hand.create_virtual_pointer();
    desk.app.roundtrip();
    desk.comp.tick_ms(500.0);
    run(&desk.comp, "poise_motion_abs 30 30");
    desk.app.roundtrip();
    let entered = desk.app.expect(pointer, "enter");
    assert_eq!(entered.word(1), part.surface);

    desk.move_to(&part, 10, 5);
    desk.commit(desk.window);
    desk.app.roundtrip();
    let moved = desk.app.expect(pointer, "motion");
    assert_eq!((moved.fixed(1), moved.fixed(2)), (20.0, 25.0));

    desk.move_to(&part, 100, 100);
    desk.commit(desk.window);
    desk.app.roundtrip();
    assert_eq!(desk.app.expect(pointer, "leave").word(1), part.surface);
}

/// The outer one takes its picture away: the ones in it go too, and come back with it as they were.
#[test]
fn a_part_of_a_part_goes_and_comes_with_the_outer_one() {
    let mut desk = desk();
    let outer = desk.part(desk.window, "set_desync");
    desk.app.draw(outer.surface, 5, 5, GREY);
    let middle = desk.part(outer.surface, "set_desync");
    desk.app.draw(middle.surface, 5, 5, GREY);
    let inner = desk.part(middle.surface, "set_desync");
    desk.move_to(&inner, 10, 10);
    desk.app.draw(inner.surface, 40, 40, RED);
    for surface in [middle.surface, outer.surface, desk.window] {
        desk.commit(surface);
    }
    assert_eq!(desk.red_at(), Some((10, 10)));
    let seat = desk.app.global("wl_seat");
    let pointer = desk.app.call(seat, "get_pointer", vec![]);
    let mut hand = InputTestClient::connect(&desk.comp.wayland_socket);
    hand.create_virtual_pointer();
    run(&desk.comp, "poise_motion_abs 30 30");
    desk.app.roundtrip();
    assert_eq!(desk.app.expect(pointer, "enter").word(1), inner.surface);

    for hidden in [&outer, &middle] {
        let nothing = vec![A::O(0), A::I(0), A::I(0)];
        desk.app.call(hidden.surface, "attach", nothing);
        desk.commit(hidden.surface);
        assert_eq!(desk.red_at(), None);
        let under = desk.app.expect(pointer, "enter").word(1);
        assert_eq!(under, desk.window, "the pointer goes on to the window");
        // It draws while nobody sees it.
        desk.app.draw(inner.surface, 40, 40, RED);
        assert_eq!(desk.red_at(), None);
        desk.app.draw(hidden.surface, 5, 5, GREY);
        assert_eq!(desk.red_at(), Some((10, 10)));
    }
}
