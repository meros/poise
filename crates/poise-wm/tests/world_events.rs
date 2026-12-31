//! Tier 1: the WM takes windows and outputs from the engine's `World`, with the engine's ids.

use poise_math::Rect;
use poise_shell::{Event, OutputInfo, Request, WindowChanges, WindowInfo, World};
use poise_wm::{OutputId, WindowId, WindowShell, WmState};

fn output(name: &str, x: f32) -> OutputInfo {
    OutputInfo {
        name: name.into(),
        make: "Poise".into(),
        model: "Virtual".into(),
        serial: String::new(),
        rect: Rect::new(x, 0.0, 1000.0, 500.0),
        usable: Rect::new(x, 0.0, 1000.0, 500.0),
        scale: 1.0,
        refresh_mhz: 60_000,
    }
}

fn window(title: &str) -> WindowInfo {
    WindowInfo {
        title: title.into(),
        app_id: "app".into(),
        ..WindowInfo::default()
    }
}

fn meta(wm: &WmState, window: WindowId) -> &poise_wm::WindowMeta {
    let node = wm.window_to_node[&window];
    wm.containers[&node].as_leaf().expect("a window")
}

fn floats(wm: &WmState, window: WindowId) -> bool {
    wm.is_floating(wm.window_to_node[&window])
}

fn desk() -> (World, WmState) {
    let mut world = World::new();
    let mut wm = WmState::new();
    let left = world.add_output(output("A", 0.0));
    wm.event(&world, &Event::OutputAdded { output: left });
    (world, wm)
}

#[test]
fn windows_and_outputs_keep_the_engines_ids() {
    let (mut world, mut wm) = desk();
    world.raise_window_ids(40);
    let a = world.open_window(window("a"));
    let events = wm.event(&world, &Event::WindowOpened { window: a });
    assert_eq!(a, WindowId(40));
    assert!(wm.window_to_node.contains_key(&a), "{events:?}");
    assert_eq!(meta(&wm, a).title, "a");

    // A second event for the same window changes nothing.
    let nodes = wm.containers.len();
    assert!(
        wm.event(&world, &Event::WindowOpened { window: a })
            .is_empty()
    );
    assert_eq!(wm.containers.len(), nodes);

    let right = world.add_output(output("B", 1000.0));
    wm.event(&world, &Event::OutputAdded { output: right });
    assert_eq!(right, OutputId(2));
    assert_eq!(wm.outputs[&right].name, "B");

    world.update_output(right, |o| {
        o.rect.w = 800.0;
        o.refresh_mhz = 120_000;
    });
    wm.event(&world, &Event::OutputChanged { output: right });
    assert!((wm.outputs[&right].rect.w - 800.0).abs() < f32::EPSILON);
    assert_eq!(wm.outputs[&right].refresh_mhz, 120_000);

    let last = world.remove_output(right).expect("there");
    wm.event(
        &world,
        &Event::OutputRemoved {
            output: right,
            last: Box::new(last),
            disabled: false,
        },
    );
    assert!(!wm.outputs.contains_key(&right));
}

#[test]
fn hints_from_the_world_place_a_new_window() {
    let (mut world, mut wm) = desk();
    let main = world.open_window(window("main"));
    wm.event(&world, &Event::WindowOpened { window: main });
    let dialog = world.open_window(WindowInfo {
        parent: Some(main),
        has_parent: true,
        pid: Some(77),
        ..window("dialog")
    });
    let mut before_it_draws = wm.clone();
    before_it_draws.event(&world, &Event::WindowOpened { window: dialog });
    assert!(before_it_draws.app_chooses_size(&world, dialog));
    world.update_window(dialog, |w| w.size = (320, 160));
    wm.event(&world, &Event::WindowOpened { window: dialog });
    let fixed = world.open_window(WindowInfo {
        min_size: (300, 200),
        max_size: (300, 200),
        x11: Some(poise_shell::X11Properties {
            class: "app".into(),
        }),
        ..window("fixed")
    });
    wm.event(&world, &Event::WindowOpened { window: fixed });

    assert!(!floats(&wm, main));
    assert!(floats(&wm, dialog));
    assert_eq!(meta(&wm, dialog).transient_for, Some(main));
    assert_eq!(meta(&wm, dialog).pid, Some(77));
    assert!(floats(&wm, fixed));
    assert_eq!(meta(&wm, fixed).shell, WindowShell::Xwayland);
    let rect = wm.window_rect(dialog).expect("placed");
    assert_eq!((rect.w, rect.h), (324.0, 164.0), "as large as it drew");
    let rect = wm.window_rect(fixed).expect("placed");
    // The client draws 300 x 200, in a border of 2.
    assert_eq!((rect.w, rect.h), (304.0, 204.0));
}

#[test]
fn changes_and_requests_reach_the_tree() {
    let (mut world, mut wm) = desk();
    let a = world.open_window(window("a"));
    wm.event(&world, &Event::WindowOpened { window: a });
    let b = world.open_window(window("b"));
    wm.event(&world, &Event::WindowOpened { window: b });

    let changes = world.update_window(a, |w| w.title = "renamed".into());
    wm.event(&world, &Event::WindowChanged { window: a, changes });
    assert_eq!(meta(&wm, a).title, "renamed");

    // A parent named later floats the window, like a new dialog.
    let changes = world.update_window(b, |w| {
        w.parent = Some(a);
        w.has_parent = true;
    });
    wm.event(&world, &Event::WindowChanged { window: b, changes });
    assert!(floats(&wm, b));
    assert_eq!(meta(&wm, b).transient_for, Some(a));

    // Content is the engine's business, and so is the size of a tile, whoever chose it.
    let changes = WindowChanges {
        size: true,
        resized_itself: true,
        has_content: true,
        ..WindowChanges::default()
    };
    assert!(
        wm.event(&world, &Event::WindowChanged { window: a, changes })
            .is_empty()
    );

    let fullscreen = Request::Fullscreen {
        output: None,
        before_open: false,
    };
    wm.event(
        &world,
        &Event::Request {
            window: a,
            request: fullscreen,
        },
    );
    assert!(wm.is_window_fullscreen(a));
    let request = Request::Unfullscreen;
    wm.event(&world, &Event::Request { window: a, request });
    assert!(!wm.is_window_fullscreen(a));
    let request = Request::Maximise { before_open: false };
    assert!(
        wm.event(&world, &Event::Request { window: a, request })
            .is_empty()
    );

    let last = world.close_window(a).expect("open");
    wm.event(
        &world,
        &Event::WindowClosed {
            window: a,
            last: Box::new(last),
        },
    );
    assert!(!wm.window_to_node.contains_key(&a));
}

/// The WM makes a stand-in output when a window opens while there is none. Its id stays above
/// every id the engine gave, and the engine can take it over without ever giving it out again.
#[test]
fn the_stand_in_output_never_shares_an_id() {
    let mut world = World::new();
    let mut wm = WmState::new();
    let gone = world.add_output(output("A", 0.0));
    wm.event(&world, &Event::OutputAdded { output: gone });
    let last = world.remove_output(gone).expect("there");
    wm.event(
        &world,
        &Event::OutputRemoved {
            output: gone,
            last: Box::new(last),
            disabled: false,
        },
    );
    let a = world.open_window(window("a"));
    wm.event(&world, &Event::WindowOpened { window: a });
    let stand_in = *wm.outputs.keys().next().expect("a stand-in output");
    assert!(stand_in > gone);
    world.adopt_output(stand_in, output("headless-0", 0.0));
    assert!(world.add_output(output("B", 0.0)) > stand_in);
}

/// The engine names the place where the window's app was started ([`WmState::place`]).
#[test]
fn a_window_opens_where_its_app_was_started() {
    let (mut world, mut wm) = desk();
    let right = world.add_output(output("B", 1000.0));
    wm.event(&world, &Event::OutputAdded { output: right });
    let run = |wm: &mut WmState, command: &str| {
        let (_, results) = wm.run_commands(command);
        assert!(results.iter().all(Result::is_ok), "{command}: {results:?}");
    };
    let name = |wm: &WmState, window| {
        let ws = wm.window_workspace(window).expect("workspace");
        (wm.workspaces[&ws].name.clone(), wm.workspaces[&ws].output)
    };
    run(&mut wm, "focus output B");
    run(&mut wm, "workspace 5:mail");
    let place = wm.place();
    // Left empty, so it is gone, and the focus is on the other output.
    run(&mut wm, "workspace 6");
    run(&mut wm, "focus output A");
    let here = world.open_window(window("here"));
    wm.event(&world, &Event::WindowOpened { window: here });

    let started = |title: &str| WindowInfo {
        started_at: place.clone(),
        ..window(title)
    };
    for title in ["first", "second"] {
        let slow = world.open_window(started(title));
        wm.event(&world, &Event::WindowOpened { window: slow });
        assert_eq!(name(&wm, slow), ("5:mail".into(), Some(right)));
        assert_eq!(wm.focused_window(), Some(here));
    }

    // A rule comes first, and then the place is not made again.
    let mut wm = WmState::new();
    let mut world = World::new();
    let only = world.add_output(output("A", 0.0));
    wm.event(&world, &Event::OutputAdded { output: only });
    let rule = poise_wm::parse_assign_rule("assign [title=\"^mine$\"] 7").expect("rule");
    wm.set_window_assigns(&[rule]);
    let mine = world.open_window(started("mine"));
    wm.event(&world, &Event::WindowOpened { window: mine });
    assert_eq!(name(&wm, mine).0, "7");
    assert!(wm.find_workspace_by_name("5:mail").is_none());
}

/// A floating window whose content is 300 x 200, and a way to say that its app drew another size.
fn floating() -> (World, WmState, WindowId) {
    let (mut world, mut wm) = desk();
    let a = world.open_window(window("a"));
    wm.event(&world, &Event::WindowOpened { window: a });
    wm.apply(poise_wm::WmCommand::SetFloating(true));
    draws(&mut world, &mut wm, a, (300, 200));
    (world, wm, a)
}

fn draws(world: &mut World, wm: &mut WmState, window: WindowId, size: (i32, i32)) {
    let mut changes = world.update_window(window, |w| w.size = size);
    changes.resized_itself = true;
    wm.event(world, &Event::WindowChanged { window, changes });
}

fn rect(wm: &WmState, window: WindowId) -> Rect {
    wm.floating_place(wm.window_to_node[&window])
}

#[test]
fn what_the_pointer_moves_follows_its_app_once_it_is_let_go() {
    let (mut world, mut wm, a) = floating();
    let start = wm.begin_floating_drag(a).expect("a drag");
    wm.update_floating_drag(a, Rect::new(20.0, 30.0, start.w, start.h));
    draws(&mut world, &mut wm, a, (400, 250));
    wm.update_floating_drag(a, Rect::new(40.0, 50.0, start.w, start.h));
    assert_eq!(rect(&wm, a), Rect::new(40.0, 50.0, start.w, start.h));
    wm.end_floating_drag(a);
    let more = (start.w + 100.0, start.h + 50.0);
    assert_eq!(rect(&wm, a), Rect::new(40.0, 50.0, more.0, more.1));
}

#[test]
fn the_size_that_the_pointer_gives_wins() {
    let (mut world, mut wm, a) = floating();
    let start = wm.begin_floating_drag(a).expect("a drag");
    wm.hold_edges(poise_shell::Edges::ALL);
    let larger = Rect::new(start.x, start.y, start.w + 60.0, start.h);
    wm.update_floating_drag(a, larger);
    draws(&mut world, &mut wm, a, (400, 250));
    assert_eq!(rect(&wm, a), larger);
    wm.end_floating_drag(a);
    assert_eq!(rect(&wm, a), larger);
}

#[test]
fn a_maximised_window_stays_so() {
    let (mut world, mut wm, a) = floating();
    let shown = |wm: &WmState| wm.containers[&wm.window_to_node[&a]].rect;
    let own = shown(&wm);
    let maximise = |wm: &mut WmState, request| {
        wm.event(&world, &Event::Request { window: a, request });
    };
    maximise(&mut wm, Request::Maximise { before_open: false });
    let all = shown(&wm);
    assert_ne!(all, own);
    draws(&mut world, &mut wm, a, (400, 250));
    assert_eq!(shown(&wm), all);
}
