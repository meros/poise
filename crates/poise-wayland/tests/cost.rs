//! What the requests of an app ask of memory, with the Wayland library around them. Each is a limit.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use fussy::client::{A, RawClient};

use poise_types::input::PenAxes;
use poise_wayland::{PenId, PenPart, TabletId};

use crate::pens;
use crate::support::{Desk, screen};

struct Counting;

#[global_allocator]
static COUNTING: Counting = Counting;

thread_local! {
    static COUNT: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: forwards everything to `System`; counting does not allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, memory: Layout) -> *mut u8 {
        let _ = COUNT.try_with(|count| count.set(count.get() + 1));
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(memory) }
    }

    unsafe fn dealloc(&self, at: *mut u8, memory: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(at, memory) }
    }
}

/// How often the server asks for memory in a round of what `say` says, once it has run a few times. Now and
/// then a list grows: that is less than once in a round.
fn allocations(desk: &mut Desk, app: &mut RawClient, say: &dyn Fn(&mut RawClient)) -> u64 {
    let mut total = 0;
    for round in 0..108 {
        say(app);
        app.flush();
        let before = COUNT.get();
        desk.serve();
        if round >= 8 {
            total += COUNT.get() - before;
        }
        desk.heard();
    }
    desk.roundtrip(app);
    total / 100
}

/// What an app says in a round, and how often the server may ask for memory then. Once is for reading at
/// all, and each object of the library takes two.
type Case<'a> = (&'a str, u64, &'a dyn Fn(&mut RawClient));

#[test]
fn a_request_takes_no_more_memory_than_its_objects() {
    let mut desk = Desk::new();
    desk.screens(&[screen(1)]);
    let mut app = desk.app();
    let surface = app.surface();
    let (output, _) = app.globals["wl_output"][0];
    let types = app.global("wp_content_type_manager_v1");
    let content = app.call(types, "get_surface_content_type", vec![A::O(surface)]);
    let shell = app.global("xdg_wm_base");
    let positioner = app.call(shell, "create_positioner", vec![]);
    let copies = app.global("wl_data_device_manager");
    let inhibitors = app.global("zwp_idle_inhibit_manager_v1");
    desk.roundtrip(&mut app);

    let cases: [Case; 7] = [
        ("nothing", 1, &|_| ()),
        ("numbers", 1, &|app| {
            app.call(positioner, "set_size", vec![A::I(10), A::I(20)]);
        }),
        ("what an app says of a surface", 1, &|app| {
            app.call(content, "set_content_type", vec![A::U(2)]);
        }),
        ("an object without data", 3, &|app| {
            let positioner = app.call(shell, "create_positioner", vec![]);
            app.call(positioner, "destroy", vec![]);
        }),
        ("an object with a number", 3, &|app| {
            let source = app.call(copies, "create_data_source", vec![]);
            app.call(source, "destroy", vec![]);
        }),
        ("an object that the host hears of", 4, &|app| {
            let inhibitor = app.call(inhibitors, "create_inhibitor", vec![A::O(surface)]);
            app.call(inhibitor, "destroy", vec![]);
        }),
        ("a screen", 22, &|app| {
            let screen = app.bind("wl_output", output, 4);
            app.call(screen, "release", vec![]);
        }),
    ];
    let counts = cases.map(|(name, limit, say)| {
        let count = allocations(&mut desk, &mut app, say);
        (name, count, limit)
    });
    assert!(counts.iter().all(|(_, n, limit)| n <= limit), "{counts:#?}");
}

/// A pen speaks a few hundred times in a second.
#[test]
fn a_pen_takes_no_memory() {
    let mut desk = Desk::new();
    desk.host
        .clients
        .add_tablet(TabletId(1), &pens::tablet("tablet"));
    let mut app = pens::App::new(&mut desk);
    let pen = PenId {
        tablet: TabletId(1),
        tool: pens::tool(7),
    };
    let axes = PenAxes {
        pressure: Some(0.5),
        distance: Some(0.1),
        tilt: Some((1.0, 2.0)),
        rotation: Some(3.0),
        ..PenAxes::default()
    };
    let mut asked = 0;
    for round in 0..108 {
        let before = COUNT.get();
        for (down, x) in [(true, 1.0), (false, 2.0)] {
            let clients = &mut desk.host.clients;
            assert!(clients.takes_pen(pen, app.id));
            assert!(clients.move_pen(pen, app.id, (x, 1.0), &axes, round));
            clients.press_pen(pen, PenPart::Tip, down, round);
            clients.press_pen(pen, PenPart::Button(0x14b), down, round);
        }
        if round >= 8 {
            asked += COUNT.get() - before;
        }
        desk.roundtrip(&mut app.c);
    }
    assert_eq!(asked, 0);
}
