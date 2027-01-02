//! What each protocol does when Poise is killed under an app, seen by a strict client.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use poise_harness::hosted::HostedDesk;
use poise_harness::raw_client::{A, Event, RawClient};

/// Wait until the running Poise has handled everything on every connection.
fn settle(desk: &HostedDesk, apps: &mut [&mut RawClient]) {
    for _ in 0..2 {
        for app in &mut *apps {
            app.roundtrip();
        }
        let _ = desk.windows();
    }
}

#[test]
fn nothing_is_announced_again() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--second-output"]);
    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("app");
    for (interface, names) in app.globals.clone() {
        for (name, version) in names {
            app.bind(&interface, name, version);
        }
    }
    app.roundtrip();
    let globals = app.globals.clone();
    let before = app.events.len();
    for _ in 0..3 {
        desk.kill_and_wait();
        app.roundtrip();
    }
    assert_eq!(app.globals, globals);
    for e in &app.events[before..] {
        let news = [
            "global",
            "global_remove",
            "format",
            "modifier",
            "supported_intent",
            "supported_alpha_mode",
            "supported_coefficients_and_ranges",
        ];
        assert!(!news.contains(&&*e.name), "{e:?}");
    }
    assert_eq!(app.count(w.role, "close"), 0);
}

#[test]
fn a_menu_closes_and_another_can_open() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("app");
    let menu = app.popup(w.xdg);
    let submenu = app.popup(menu.xdg);
    desk.kill_and_wait();
    app.roundtrip();
    let closed: Vec<u32> = app
        .events
        .iter()
        .filter(|e| e.name == "popup_done")
        .map(|e| e.object)
        .collect();
    assert_eq!(closed, [submenu.role, menu.role], "children close first");

    // The app does not know yet and goes on drawing, then cleans up.
    app.draw(submenu.surface, 60, 40, 0xff00_00ff);
    app.roundtrip();
    app.close_window(submenu);
    app.close_window(menu);
    app.roundtrip();
    let again = app.popup(w.xdg);
    assert_eq!(app.count(again.role, "popup_done"), 0);

    // A role can also be given anew to the same surface.
    desk.kill_and_wait();
    app.expect(again.role, "popup_done");
    app.call(again.role, "destroy", vec![]);
    let top = app.call(again.xdg, "get_toplevel", vec![]);
    app.call(top, "set_title", vec![A::S("was a menu")]);
    app.call(again.surface, "attach", vec![A::O(0), A::I(0), A::I(0)]);
    app.call(again.surface, "commit", vec![]);
    let seen = app.count(again.xdg, "configure");
    assert!(app.wait(|a| a.count(again.xdg, "configure") > seen));
    app.draw(again.surface, 100, 100, 0xffff_ffff);
    app.roundtrip();
    let names: Vec<String> = desk.windows().into_iter().map(|w| w.0).collect();
    assert_eq!(names, ["app", "was a menu"]);
}

#[test]
fn a_menu_can_open_while_poise_is_gone() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("app");
    let menu = app.popup(w.xdg);
    let next = desk.kill();
    // On a menu that is about to be closed.
    let sub = app.popup(menu.xdg);
    desk.wait_for(next);
    app.expect(menu.role, "popup_done");
    app.expect(sub.role, "popup_done");
    app.close_window(sub);
    app.close_window(menu);
    app.roundtrip();
}

fn offer(app: &mut RawClient, text: &str) -> u32 {
    let manager = app.global("wl_data_device_manager");
    let source = app.call(manager, "create_data_source", vec![]);
    app.call(source, "offer", vec![A::S("text/plain")]);
    app.call(source, "offer", vec![A::S(text)]);
    source
}

fn data_device(app: &mut RawClient) -> u32 {
    let manager = app.global("wl_data_device_manager");
    let seat = app.global("wl_seat");
    app.call(manager, "get_data_device", vec![A::O(seat)])
}

fn keyboard(app: &mut RawClient) -> u32 {
    let seat = app.global("wl_seat");
    app.call(seat, "get_keyboard", vec![])
}

/// Paste what is on the clipboard: `copier` writes its answer.
fn paste(paster: &mut RawClient, device: u32, copier: &mut RawClient, source: u32) -> String {
    paster.roundtrip();
    let offer = paster.of(device, "selection").last().expect("selection");
    let offer = offer.word(0);
    assert_ne!(offer, 0, "the clipboard is empty");
    let (mut read, write) = UnixStream::pair().unwrap();
    let write = A::Fd(OwnedFd::from(write));
    paster.call(offer, "receive", vec![A::S("text/plain"), write]);
    paster.roundtrip();
    copier.expect(source, "send");
    {
        let sent = copier.of(source, "send").last().unwrap().args[1].clone();
        let poise_host::wire::Arg::Fd(fd) = sent else {
            panic!("no descriptor");
        };
        // SAFETY: `fd` is open until the end of this block.
        let fd = unsafe { BorrowedFd::borrow_raw(fd.as_raw_fd()) };
        let mut out = UnixStream::from(fd.try_clone_to_owned().unwrap());
        out.write_all(b"copied").unwrap();
    }
    copier.events.retain(|e| e.name != "send");
    paster.roundtrip();
    let mut text = String::new();
    read.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    read.read_to_string(&mut text).unwrap();
    text
}

#[test]
fn the_clipboard_survives() {
    let desk = HostedDesk::start();
    let mut copier = RawClient::connect(&desk.wayland_socket);
    let keys = keyboard(&mut copier);
    let device = data_device(&mut copier);
    copier.window("copier");
    let serial = copier.expect(keys, "enter").word(0);
    let source = offer(&mut copier, "x-test/one");
    copier.call(device, "set_selection", vec![A::O(source), A::U(serial)]);
    copier.roundtrip();

    let mut paster = RawClient::connect(&desk.wayland_socket);
    let target = data_device(&mut paster);
    paster.window("paster");
    assert_eq!(
        paste(&mut paster, target, &mut copier, source),
        "copied",
        "before a switch"
    );
    for _ in 0..2 {
        desk.kill_and_wait();
        settle(&desk, &mut [&mut copier, &mut paster]);
        assert_eq!(paste(&mut paster, target, &mut copier, source), "copied");
    }
    assert_eq!(copier.count(source, "cancelled"), 0);

    // A new copy replaces the old one, and its owner hears that.
    let keys = keyboard(&mut paster);
    let serial = paster.expect(keys, "enter").word(0);
    let new = offer(&mut paster, "x-test/two");
    paster.call(target, "set_selection", vec![A::O(new), A::U(serial)]);
    settle(&desk, &mut [&mut copier, &mut paster]);
    copier.expect(source, "cancelled");
}

#[test]
fn keys_and_pointer_are_let_go_and_come_back() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let keys = keyboard(&mut app);
    let seat = app.global("wl_seat");
    let pointer = app.call(seat, "get_pointer", vec![]);
    let w = app.window("app");
    let _ = desk.command("poise_motion_abs 300 300");
    app.expect(keys, "enter");
    app.expect(pointer, "enter");
    let _ = desk.command("poise_key 30 1");
    app.expect(keys, "key");
    desk.wait_until_saved();
    for round in 1..4 {
        desk.kill_and_wait();
        app.roundtrip();
        // The strict client checks that each enter has its leave.
        assert!(app.wait(|a| a.count(keys, "enter") == round + 1));
        assert!(app.wait(|a| a.count(pointer, "enter") == round + 1));
        assert_eq!(app.count(keys, "leave"), round);
        assert_eq!(app.count(pointer, "leave"), round);
        // An app repeats a key itself, as it was told to. It goes on so, and with none of the old keys.
        let repeat: Vec<_> = app.of(keys, "repeat_info").collect();
        let words = |e: &Event| (e.word(0), e.word(1));
        assert_eq!(words(repeat.last().unwrap()), words(repeat[0]));
        assert!(words(repeat[0]).0 > 0);
        assert!(app.of(keys, "enter").last().unwrap().list(2).is_empty());
        let at = app.of(pointer, "enter").last().unwrap();
        assert_eq!(
            (at.word(1), at.word(2), at.word(3)),
            (w.surface, 300 << 8, 300 << 8)
        );
    }
    // A key that was down over the switch is not stuck.
    let _ = desk.command("poise_key 30 1");
    let _ = desk.command("poise_key 30 0");
    app.roundtrip();
    assert_eq!(app.of(keys, "key").last().unwrap().word(3), 0);
}

#[test]
fn frame_callbacks_and_buffers_come_back() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("app");
    for _ in 0..3 {
        let frame = app.call(w.surface, "frame", vec![]);
        let old = app.draw(w.surface, 300, 200, 0xffff_0000);
        app.flush();
        desk.kill_and_wait();
        app.expect(frame, "done");
        let frame = app.call(w.surface, "frame", vec![]);
        app.draw(w.surface, 300, 200, 0xff00_ff00);
        app.expect(old, "release");
        // Once the new picture is shown there is nothing left that could release the old one.
        app.expect(frame, "done");
        app.roundtrip();
        assert_eq!(app.count(old, "release"), 1);
        app.call(old, "destroy", vec![]);
        app.events.clear();
        app.roundtrip();
    }
}

#[test]
fn state_set_before_a_commit_is_kept() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let shell = app.global("xdg_wm_base");
    let surface = app.surface();
    let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
    let top = app.call(xdg, "get_toplevel", vec![]);
    app.call(top, "set_title", vec![A::S("half made")]);
    app.roundtrip();
    // No commit yet: nothing may come of it until the app goes on.
    desk.kill_and_wait();
    app.roundtrip();
    assert_eq!(app.count(xdg, "configure"), 0);
    app.call(surface, "commit", vec![]);
    app.expect(xdg, "configure");
    // Configured, but no buffer.
    desk.kill_and_wait();
    app.roundtrip();
    let buffer = app.buffer(50, 50, 0xffff_ffff);
    app.call(surface, "attach", vec![A::O(buffer), A::I(0), A::I(0)]);
    app.roundtrip();
    // Attached, but not committed.
    let before = desk.windows();
    desk.kill_and_wait();
    assert_eq!(desk.windows(), before);
    app.call(surface, "commit", vec![]);
    app.roundtrip();
    let names: Vec<String> = desk.windows().into_iter().map(|w| w.0).collect();
    assert_eq!(names, ["half made"]);
}

#[test]
fn layer_surfaces_and_subsurfaces_come_back() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--gles"]);
    let mut bar = RawClient::connect(&desk.wayland_socket);
    let shell = bar.global("zwlr_layer_shell_v1");
    let surface = bar.surface();
    let args = vec![A::O(surface), A::O(0), A::U(2), A::S("bar")];
    let role = bar.call(shell, "get_layer_surface", args);
    bar.call(role, "set_size", vec![A::U(0), A::U(30)]);
    bar.call(role, "set_anchor", vec![A::U(1 | 4 | 8)]);
    bar.call(role, "set_exclusive_zone", vec![A::I(30)]);
    bar.call(surface, "commit", vec![]);
    let size = bar.expect(role, "configure");
    assert_eq!((size.word(1), size.word(2)), (1280, 30));
    bar.draw(surface, 1280, 30, 0xff11_2233);

    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("app");
    let sub = app.global("wl_subcompositor");
    let child = app.surface();
    let role_of_child = app.call(sub, "get_subsurface", vec![A::O(child), A::O(w.surface)]);
    app.call(role_of_child, "set_position", vec![A::I(7), A::I(9)]);
    app.draw(child, 20, 20, 0xffff_ffff);
    app.draw(w.surface, 1280, 690, 0xff00_00ff);
    settle(&desk, &mut [&mut bar, &mut app]);
    let before = desk.windows();
    assert_eq!(before[0].2, [0, 30, 1280, 690]);
    let picture = desk.picture().expect("a picture");
    // Windows are drawn with effects, so the colors are not exact.
    let mut pixels = picture.data.chunks_exact(4);
    assert!(
        pixels.clone().any(|p| p[0] > 220 && p[1] > 220),
        "subsurface"
    );
    assert!(
        pixels.any(|p| p[0] < 60 && p[1] < 60 && p[2] > 220),
        "window"
    );
    for _ in 0..3 {
        desk.kill_and_wait();
        settle(&desk, &mut [&mut bar, &mut app]);
        assert_eq!(desk.windows(), before);
        assert!(desk.picture().unwrap().data == picture.data);
        assert_eq!(bar.count(role, "closed"), 0);
    }
}

/// Poise dies after it asked for a new size and before the apps have drawn it. Windows and panels may
/// have any size, also with a viewport that crops their picture.
#[test]
fn pictures_of_the_size_before_a_change_come_back() {
    let desk = HostedDesk::start();
    let mut bar = RawClient::connect(&desk.wayland_socket);
    let shell = bar.global("zwlr_layer_shell_v1");
    let surface = bar.surface();
    let args = vec![A::O(surface), A::O(0), A::U(2), A::S("bar")];
    let role = bar.call(shell, "get_layer_surface", args);
    bar.call(role, "set_size", vec![A::U(0), A::U(30)]);
    bar.call(role, "set_anchor", vec![A::U(1 | 4 | 8)]);
    bar.call(role, "set_exclusive_zone", vec![A::I(30)]);
    bar.call(surface, "commit", vec![]);
    bar.expect(role, "configure");
    bar.draw(surface, 1280, 30, 0xff11_2233);

    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("app");
    let viewporter = app.global("wp_viewporter");
    let viewport = app.call(viewporter, "get_viewport", vec![A::O(w.surface)]);
    let whole = [0.0, 0.0, 1280.0, 690.0].map(A::F);
    app.call(viewport, "set_source", whole.into());
    app.call(viewport, "set_destination", vec![A::I(1280), A::I(690)]);
    app.draw(w.surface, 1280, 690, 0xff00_00ff);
    settle(&desk, &mut [&mut bar, &mut app]);

    for change in [
        "scale 1.25",
        "mode 1000x600@60Hz",
        "transform 90",
        "scale 1",
    ] {
        let configures = (bar.count(role, "configure"), app.count(w.xdg, "configure"));
        assert!(desk.command(&format!("output * {change}")).contains("true"));
        let asked = bar.wait(|c| c.count(role, "configure") > configures.0);
        assert!(asked, "{change}: no new size for the panel");
        let asked = app.wait(|c| c.count(w.xdg, "configure") > configures.1);
        assert!(asked, "{change}: no new size for the window");
        desk.wait_until_saved();
        desk.kill_and_wait();
        settle(&desk, &mut [&mut bar, &mut app]);
        assert_eq!((&bar.error, &app.error), (&None, &None), "{change}");
        assert_eq!(bar.count(role, "closed"), 0, "{change}");
        assert_eq!(desk.windows().len(), 1, "{change}");
        // The pictures are still those from before the first change.
        bar.call(surface, "commit", vec![]);
        app.call(w.surface, "commit", vec![]);
        settle(&desk, &mut [&mut bar, &mut app]);
    }
}

#[test]
fn a_pointer_lock_comes_back() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let seat = app.global("wl_seat");
    let pointer = app.call(seat, "get_pointer", vec![]);
    let relative = app.global("zwp_relative_pointer_manager_v1");
    let relative = app.call(relative, "get_relative_pointer", vec![A::O(pointer)]);
    let w = app.window("game");
    let _ = desk.command("poise_motion_abs 300 300");
    app.expect(pointer, "enter");
    let constraints = app.global("zwp_pointer_constraints_v1");
    let args = vec![A::O(w.surface), A::O(pointer), A::O(0), A::U(2)];
    let lock = app.call(constraints, "lock_pointer", args);
    app.expect(lock, "locked");
    desk.kill_and_wait();
    app.roundtrip();
    assert!(app.wait(|a| a.count(lock, "locked") == 2));
    assert_eq!(app.count(lock, "unlocked"), 1);
    let _ = desk.command("poise_motion_rel 5 0");
    app.expect(relative, "relative_motion");
}

#[test]
fn a_drag_is_cancelled() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let seat = app.global("wl_seat");
    let pointer = app.call(seat, "get_pointer", vec![]);
    let device = data_device(&mut app);
    let w = app.window("files");
    let _ = desk.command("poise_motion_abs 300 300");
    app.expect(pointer, "enter");
    let manager = app.global("zwlr_virtual_pointer_manager_v1");
    let mouse = app.call(manager, "create_virtual_pointer", vec![A::O(0)]);
    let press = |app: &mut RawClient, state: u32| {
        app.call(mouse, "button", vec![A::U(1), A::U(0x110), A::U(state)]);
        app.call(mouse, "frame", vec![]);
        app.roundtrip();
    };
    press(&mut app, 1);
    let serial = app.expect(pointer, "button").word(0);
    let source = offer(&mut app, "x-test/file");
    app.call(source, "set_actions", vec![A::U(1)]);
    let args = vec![A::O(source), A::O(w.surface), A::O(0), A::U(serial)];
    app.call(device, "start_drag", args);
    app.call(mouse, "motion", vec![A::U(2), A::F(5.0), A::F(5.0)]);
    app.call(mouse, "frame", vec![]);
    app.expect(device, "enter");

    desk.kill_and_wait();
    app.expect(source, "cancelled");
    app.call(source, "destroy", vec![]);
    app.roundtrip();
    assert_eq!(app.count(device, "leave"), 1);
    // The pointer works again, and another drag too.
    assert!(app.wait(|a| a.count(pointer, "enter") == 2 || a.count(pointer, "motion") > 0));
    press(&mut app, 1);
    press(&mut app, 0);
    assert!(app.count(pointer, "button") >= 2);
}

/// A tab in the hand is a tile after the switch: its drag is given up, and the app hears so.
#[test]
fn a_tab_that_is_dragged_out_lands() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let seat = app.global("wl_seat");
    let pointer = app.call(seat, "get_pointer", vec![]);
    let device = data_device(&mut app);
    let browser = app.window("browser");
    let _ = desk.command("poise_motion_abs 300 300");
    app.expect(pointer, "enter");
    let _ = desk.command("poise_button 272 1");
    let serial = app.expect(pointer, "button").word(0);
    let source = offer(&mut app, "x-test/tab");
    let manager = app.global("xdg_toplevel_drag_manager_v1");
    let drag = app.call(manager, "get_xdg_toplevel_drag", vec![A::O(source)]);
    let args = vec![A::O(source), A::O(browser.surface), A::O(0), A::U(serial)];
    app.call(device, "start_drag", args);
    let tab = {
        let shell = app.global("xdg_wm_base");
        let surface = app.surface();
        let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let role = app.call(xdg, "get_toplevel", vec![]);
        app.call(role, "set_title", vec![A::S("tab")]);
        app.call(drag, "attach", vec![A::O(role), A::I(20), A::I(10)]);
        app.call(surface, "commit", vec![]);
        app.expect(xdg, "configure");
        app.draw(surface, 200, 100, 0xff33_66aa);
        app.roundtrip();
        surface
    };
    let _ = desk.command("poise_motion_abs 500 320");
    let floating = |desk: &HostedDesk| {
        let mut left = vec![desk.tree()];
        let mut count = 0;
        while let Some(node) = left.pop() {
            count += node.floating_nodes.len();
            left.extend(node.nodes);
        }
        count
    };
    assert_eq!(floating(&desk), 1, "it is in the hand");

    desk.kill_and_wait();
    app.expect(source, "cancelled");
    app.call(drag, "destroy", vec![]);
    app.call(source, "destroy", vec![]);
    app.draw(tab, 200, 100, 0xff33_66aa);
    app.roundtrip();
    assert_eq!(desk.windows().len(), 2);
    assert_eq!(floating(&desk), 0, "and a tile after it");
    // Nothing holds the pointer, and the next Poise takes the next drag.
    let _ = desk.command("poise_motion_abs 310 300");
    let _ = desk.command("poise_button 272 1");
    let _ = desk.command("poise_button 272 0");
    app.roundtrip();
    let source = offer(&mut app, "x-test/tab");
    app.call(manager, "get_xdg_toplevel_drag", vec![A::O(source)]);
    app.roundtrip();
}

#[test]
fn text_input_and_input_method_go_on() {
    let desk = HostedDesk::start();
    let mut ime = RawClient::connect(&desk.wayland_socket);
    let seat = ime.global("wl_seat");
    let manager = ime.global("zwp_input_method_manager_v2");
    let method = ime.call(manager, "get_input_method", vec![A::O(seat)]);
    ime.roundtrip();

    let mut app = RawClient::connect(&desk.wayland_socket);
    let seat = app.global("wl_seat");
    let manager = app.global("zwp_text_input_manager_v3");
    let input = app.call(manager, "get_text_input", vec![A::O(seat)]);
    app.window("editor");
    let mut commits = 0;
    for round in 1..4 {
        assert!(app.wait(|a| a.count(input, "enter") == round));
        app.call(input, "enable", vec![]);
        app.call(input, "commit", vec![]);
        commits += 1;
        app.roundtrip();
        assert!(ime.wait(|i| i.count(method, "activate") == round));
        ime.roundtrip();
        let dones = ime.count(method, "done") as u32;
        ime.call(method, "commit_string", vec![A::S("é")]);
        ime.call(method, "commit", vec![A::U(dones)]);
        ime.roundtrip();
        assert!(
            app.wait(|a| a.count(input, "commit_string") == round),
            "round {round}"
        );
        // The app may use the text only when the serial is the number of its commits.
        let done = app.expect(input, "done");
        assert_eq!(done.word(0), commits);
        desk.kill_and_wait();
        app.roundtrip();
        ime.roundtrip();
        assert_eq!(app.count(input, "leave"), round);
        assert!(ime.count(method, "deactivate") >= round);
    }
}

/// A browser has a text input for each of its views. All of them hear about the focus, and the one
/// that the app enables gets the text, also when it is not the first.
#[test]
fn every_text_input_of_an_app_works() {
    let desk = HostedDesk::start();
    let mut ime = RawClient::connect(&desk.wayland_socket);
    let seat = ime.global("wl_seat");
    let manager = ime.global("zwp_input_method_manager_v2");
    let method = ime.call(manager, "get_input_method", vec![A::O(seat)]);
    ime.roundtrip();

    let mut app = RawClient::connect(&desk.wayland_socket);
    let seat = app.global("wl_seat");
    let manager = app.global("zwp_text_input_manager_v3");
    let first = app.call(manager, "get_text_input", vec![A::O(seat)]);
    let second = app.call(manager, "get_text_input", vec![A::O(seat)]);
    app.window("browser");
    for round in 1..3 {
        for input in [first, second] {
            assert!(app.wait(|a| a.count(input, "enter") == round));
        }
        app.call(second, "enable", vec![]);
        app.call(second, "commit", vec![]);
        app.roundtrip();
        assert!(ime.wait(|i| i.count(method, "activate") == round));
        ime.roundtrip();
        let dones = ime.count(method, "done") as u32;
        ime.call(method, "commit_string", vec![A::S("é")]);
        ime.call(method, "commit", vec![A::U(dones)]);
        ime.roundtrip();
        assert!(app.wait(|a| a.count(second, "commit_string") == round));
        assert_eq!(app.count(first, "commit_string"), 0);
        desk.kill_and_wait();
        app.roundtrip();
        ime.roundtrip();
        for input in [first, second] {
            assert_eq!(app.count(input, "leave"), round);
        }
    }
}

#[test]
fn a_protocol_can_disappear() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("app");
    let manager = app.global("wp_viewporter");
    let viewport = app.call(manager, "get_viewport", vec![A::O(w.surface)]);
    app.call(viewport, "set_destination", vec![A::I(300), A::I(200)]);
    app.call(w.surface, "commit", vec![]);
    app.roundtrip();
    let old = desk.poise_command(&["--without", "wp_viewporter", "--without", "wp_viewport"]);
    let reply = desk.ask(&serde_json::json!({"cmd": "switch", "command": old}));
    assert_eq!(reply.unwrap()["ok"], true);
    app.roundtrip();
    assert!(!app.globals.contains_key("wp_viewporter"));
    // The app still has the objects, and must be able to use and destroy them.
    app.call(viewport, "set_destination", vec![A::I(400), A::I(200)]);
    let other = app.window("other");
    let another = app.call(manager, "get_viewport", vec![A::O(other.surface)]);
    app.call(another, "destroy", vec![]);
    app.draw(w.surface, 100, 100, 0xffff_ffff);
    app.roundtrip();
    // It comes back with the next build.
    let reply = desk.ask(&serde_json::json!({"cmd": "switch", "back": true}));
    assert_eq!(reply.unwrap()["ok"], true);
    app.roundtrip();
    assert!(app.globals.contains_key("wp_viewporter"));
    app.call(viewport, "destroy", vec![]);
    app.roundtrip();
}

/// Night light: the ramp is the client's file, so the next Poise reads it again.
#[test]
fn night_light_stays() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &[]);
    let mut app = RawClient::connect(&desk.wayland_socket);
    let manager = app.global("zwlr_gamma_control_manager_v1");
    let output = app.global("wl_output");
    let control = app.call(manager, "get_gamma_control", vec![A::O(output)]);
    let size = app.expect(control, "gamma_size").word(0) as usize;
    let mut table = tempfile::tempfile().expect("table");
    // Red ends at 0xffff, green and blue lower.
    for top in [0xffff_usize, 0x9000, 0x4000] {
        for at in 0..size {
            let level = (top * at / (size - 1)) as u16;
            table.write_all(&level.to_ne_bytes()).expect("write");
        }
    }
    app.call(control, "set_gamma", vec![A::Fd(table.into())]);
    app.roundtrip();
    let head = |desk: &HostedDesk| {
        let seen: serde_json::Value = serde_json::from_str(&desk.inspect("v2")).expect("json");
        seen["heads"][0].clone()
    };
    for _ in 0..3 {
        let head = head(&desk);
        assert_eq!(head["gamma_control"], true, "{head}");
        assert_eq!(head["gamma_ramp_len"], size * 3, "{head}");
        assert_eq!(head["gamma_ramp_red_last"], 0xffff, "{head}");
        assert_eq!(app.count(control, "failed"), 0);
        desk.kill_and_wait();
        app.roundtrip();
    }
}

/// A token object goes over a switch as it was: one that made its token stays used, and one that
/// has not still can.
#[test]
fn activation_tokens_go_on_after_a_switch() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let _window = app.window("app");
    let seat = app.global("wl_seat");
    let manager = app.global("xdg_activation_v1");
    let used = app.call(manager, "get_activation_token", vec![]);
    app.call(used, "commit", vec![]);
    let word = app.expect(used, "done").text(0);
    let open = app.call(manager, "get_activation_token", vec![]);
    app.call(open, "set_serial", vec![A::U(1), A::O(seat)]);
    app.roundtrip();
    desk.kill_and_wait();
    app.roundtrip();
    assert_eq!(app.count(used, "done"), 1, "it hears nothing twice");
    assert_eq!(app.count(open, "done"), 0);
    app.call(open, "commit", vec![]);
    let next = app.expect(open, "done").text(0);
    assert!(!next.is_empty() && next != word);
    app.call(used, "destroy", vec![]);
    app.call(open, "destroy", vec![]);
    app.roundtrip();
}

/// Idle and not idle take turns also over a switch, and a video goes on keeping the screen awake.
/// The test moves the clock, so a slow computer makes nobody idle.
#[test]
fn who_waits_for_idleness_goes_on_waiting_after_a_switch() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--manual-clock"]);
    let mut app = RawClient::connect(&desk.wayland_socket);
    let window = app.window("video");
    let seat = app.global("wl_seat");
    let notifier = app.global("ext_idle_notifier_v1");
    let wait = || vec![A::U(50), A::O(seat)];
    let all = app.call(notifier, "get_idle_notification", wait());
    let hands = app.call(notifier, "get_input_idle_notification", wait());
    let told = |app: &RawClient, who| (app.count(who, "idled"), app.count(who, "resumed"));
    app.roundtrip();
    desk.tick(49);
    settle(&desk, &mut [&mut app]);
    assert_eq!((told(&app, all), told(&app, hands)), ((0, 0), (0, 0)));
    desk.tick(1);
    app.expect(all, "idled");
    app.expect(hands, "idled");

    let manager = app.global("zwp_idle_inhibit_manager_v1");
    let inhibitor = app.call(manager, "create_inhibitor", vec![A::O(window.surface)]);
    app.expect(all, "resumed");
    desk.kill_and_wait();
    settle(&desk, &mut [&mut app]);
    desk.tick(50);
    assert!(app.wait(|c| c.count(hands, "idled") == 2));
    settle(&desk, &mut [&mut app]);
    assert_eq!(told(&app, hands), (2, 1));
    assert_eq!(told(&app, all), (1, 1), "the video still plays");

    app.call(inhibitor, "destroy", vec![]);
    settle(&desk, &mut [&mut app]);
    desk.tick(50);
    assert!(app.wait(|c| c.count(all, "idled") == 2));
    settle(&desk, &mut [&mut app]);
    assert_eq!(told(&app, all), (2, 1));
    assert_eq!(told(&app, hands), (2, 1));
}

/// While the apps come back the next Poise does not know yet what keeps the screen awake, and that
/// must not look like idleness, also not to somebody who waits no time at all.
#[test]
fn nobody_is_idle_before_the_session_is_back() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let window = app.window("video");
    let seat = app.global("wl_seat");
    let manager = app.global("zwp_idle_inhibit_manager_v1");
    app.call(manager, "create_inhibitor", vec![A::O(window.surface)]);
    settle(&desk, &mut [&mut app]);
    let notifier = app.global("ext_idle_notifier_v1");
    let wait = || vec![A::U(0), A::O(seat)];
    let all = app.call(notifier, "get_idle_notification", wait());
    let hands = app.call(notifier, "get_input_idle_notification", wait());
    for round in 1..4 {
        assert!(app.wait(|a| a.count(hands, "idled") == round));
        desk.kill_and_wait();
        settle(&desk, &mut [&mut app]);
        assert_eq!(app.count(all, "idled"), 0, "the video still plays");
    }
    assert!(app.wait(|a| a.count(hands, "idled") == 4));
    settle(&desk, &mut [&mut app]);
    assert_eq!(app.count(hands, "idled"), 4, "told once by each Poise");
}

/// A rule that was set with a command, which no config brings back, holds in the next Poise too.
#[test]
fn a_window_keeps_the_screen_awake_by_rule_over_a_switch() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    app.window("game");
    let seat = app.global("wl_seat");
    let notifier = app.global("ext_idle_notifier_v1");
    let wait = || vec![A::U(50), A::O(seat)];
    let all = app.call(notifier, "get_idle_notification", wait());
    let hands = app.call(notifier, "get_input_idle_notification", wait());
    let reply = desk.command("[title=game] inhibit_idle open");
    assert!(reply.contains("true"), "{reply}");
    settle(&desk, &mut [&mut app]);
    for round in 1..3 {
        desk.tick(50);
        assert!(app.wait(|a| a.count(hands, "idled") == round));
        settle(&desk, &mut [&mut app]);
        assert_eq!(app.count(all, "idled"), 0, "the rule holds");
        desk.kill_and_wait();
        settle(&desk, &mut [&mut app]);
    }
    let reply = desk.command("[title=game] inhibit_idle none");
    assert!(reply.contains("true"), "{reply}");
    settle(&desk, &mut [&mut app]);
    desk.tick(50);
    assert!(app.wait(|a| a.count(all, "idled") == 1));
}
