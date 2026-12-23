//! Tier 3: only a mapped toplevel takes a place in the layout, as in sway (dogfood: a link from
//! another app opens in Chrome's existing window, and for a moment a new window took space on the
//! workspace).
//!
//! A toplevel is mapped from its first commit with a buffer until it commits a null buffer or goes
//! away. Before that its client has only made the initial commit and heard the initial configure.
//! That configure already carries the size the window will get when it maps, so its first frame
//! is right. But the windows already there keep their place, their size and the focus until it
//! maps: a toplevel that is destroyed without ever mapping never moved anything.

use std::time::{Duration, Instant};

use poise_config::PoiseConfig;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_ipc::types::IpcTreeNode;

const W: u32 = 1280;
const H: u32 = 720;

fn compositor() -> HeadlessCompositor {
    let mut config = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    config.appearance.look = poise_config::LookKind::Fx;
    HeadlessCompositor::start_with_config(W, H, config)
}

/// A window of the tree: its app id, its rect and whether it has the focus.
type Shown = (String, (i32, i32, i32, i32), bool);

/// The windows of the tree as `(app_id, rect, focused)`, sorted by app id.
fn windows(comp: &HeadlessCompositor) -> Vec<Shown> {
    fn walk(node: &IpcTreeNode, out: &mut Vec<Shown>) {
        if let Some(app_id) = &node.app_id {
            let r = &node.rect;
            out.push((app_id.clone(), (r.x, r.y, r.width, r.height), node.focused));
        }
        for child in node.nodes.iter().chain(&node.floating_nodes) {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    walk(&comp.get_tree(), &mut out);
    out.sort();
    out
}

/// A mapped window, settled at its size.
fn mapped(comp: &HeadlessCompositor, app_id: &str) -> WaylandTestClient {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel(app_id, app_id);
    client.pump(Duration::from_millis(60));
    client
}

/// Ack the latest configure and commit a buffer of its size, until the sizes stop changing.
fn settle_all(clients: &mut [&mut WaylandTestClient]) {
    for _ in 0..4 {
        for c in clients.iter_mut() {
            c.pump(Duration::from_millis(20));
            c.commit_solid_shm_buffer(0xFF33_66AA);
        }
    }
}

/// Create a toplevel and make its initial commit, without a buffer; wait for the configure.
fn unmapped(comp: &HeadlessCompositor, app_id: &str) -> WaylandTestClient {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    let qh = client.queue.handle();
    let surface = client
        .state
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let xdg = client
        .state
        .wm_base
        .as_ref()
        .expect("xdg_wm_base")
        .get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_title(app_id.into());
    toplevel.set_app_id(app_id.into());
    surface.commit();
    client.state.surface = Some(surface);
    client.state.xdg_surface = Some(xdg);
    client.state.toplevel = Some(toplevel);
    client.wait_for_configure();
    client
}

/// Commit a null buffer: the toplevel unmaps.
fn unmap(client: &mut WaylandTestClient) {
    if let Some(surface) = &client.state.surface {
        surface.attach(None, 0, 0);
        surface.commit();
    }
    let _ = client.queue.roundtrip(&mut client.state);
}

/// After an unmap the client starts over: the initial commit, then the initial configure.
fn initial_commit_again(client: &mut WaylandTestClient) -> (i32, i32) {
    if let Some(surface) = &client.state.surface {
        surface.commit();
    }
    client.wait_for_configure()
}

#[test]
fn a_toplevel_destroyed_before_it_maps_never_touches_the_layout() {
    let comp = compositor();
    let mut a = mapped(&comp, "a");
    let mut b = mapped(&comp, "b");
    settle_all(&mut [&mut a, &mut b]);
    let before = windows(&comp);
    assert_eq!(before.len(), 2, "two windows tile: {before:?}");
    let (a_configures, b_configures) = (a.state.configure_count, b.state.configure_count);
    let (a_size, b_size) = (a.state.last_configure_size, b.state.last_configure_size);

    let mut ghost = unmapped(&comp, "ghost");
    assert!(
        ghost.state.last_configure_size.is_some(),
        "the unmapped toplevel hears its initial configure"
    );

    // Past the look's settle timeout (200 ms): nothing may give the ghost a place meanwhile.
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(400) {
        ghost.pump(Duration::from_millis(10));
        a.pump(Duration::from_millis(5));
        b.pump(Duration::from_millis(5));
        comp.tick_ms(16.0);
        let now = windows(&comp);
        assert_eq!(
            now,
            before,
            "{} ms after the initial commit, the layout changed for a toplevel that never mapped",
            start.elapsed().as_millis()
        );
    }

    if let Some(t) = ghost.state.toplevel.take() {
        t.destroy();
    }
    if let Some(x) = ghost.state.xdg_surface.take() {
        x.destroy();
    }
    if let Some(s) = ghost.state.surface.take() {
        s.destroy();
    }
    let _ = ghost.queue.roundtrip(&mut ghost.state);
    for _ in 0..10 {
        a.pump(Duration::from_millis(10));
        b.pump(Duration::from_millis(10));
        comp.tick_ms(16.0);
        assert_eq!(windows(&comp), before, "the destroy moved nothing");
    }
    assert_eq!(
        (a.state.configure_count, b.state.configure_count),
        (a_configures, b_configures),
        "the mapped windows were never configured for the ghost"
    );
    assert_eq!(
        (a.state.last_configure_size, b.state.last_configure_size),
        (a_size, b_size)
    );
}

#[test]
fn an_unmapped_toplevel_leaves_the_layout_and_comes_back_when_it_maps_again() {
    let comp = compositor();
    let mut a = mapped(&comp, "a");
    let full = a.state.last_configure_size.expect("a is configured");
    let mut c = mapped(&comp, "c");
    settle_all(&mut [&mut a, &mut c]);
    let half = a.state.last_configure_size.expect("a is configured");
    assert!(half.0 < full.0, "a shares the workspace with c: {half:?}");
    assert_eq!(windows(&comp).len(), 2);

    unmap(&mut c);
    assert_eq!(
        a.wait_for_size(full),
        full,
        "a takes the whole workspace once c unmaps"
    );
    let alone = windows(&comp);
    assert_eq!(
        alone.len(),
        1,
        "only mapped windows are in the tree: {alone:?}"
    );
    assert_eq!(alone[0].0, "a");

    // c starts over: its initial configure already has the size it will map at, while a keeps
    // the whole workspace until then.
    let a_configures = a.state.configure_count;
    let size = initial_commit_again(&mut c);
    assert_eq!(size, half, "c is told the size it will have when it maps");
    for _ in 0..10 {
        a.pump(Duration::from_millis(10));
        comp.tick_ms(16.0);
    }
    assert_eq!(windows(&comp), alone, "the layout waits for c to map");
    assert_eq!(a.state.configure_count, a_configures);

    c.commit_solid_shm_buffer(0xFF20_C040);
    assert_eq!(a.wait_for_size(half), half, "c maps: a gives it half again");
    assert_eq!(windows(&comp).len(), 2);
}

#[test]
fn the_initial_configure_has_the_rect_the_window_maps_at() {
    let comp = compositor();
    let mut a = mapped(&comp, "a");
    let full = a.state.last_configure_size.expect("a is configured");

    let mut c = unmapped(&comp, "c");
    let first = c.state.last_configure_size.expect("c is configured");
    assert!(
        first.0 > 0 && first.1 > 0 && first.0 < full.0,
        "the initial configure has the tiled size, not 0x0 or the whole output: {first:?}"
    );

    c.commit_solid_shm_buffer(0xFF20_C040);
    settle_all(&mut [&mut a, &mut c]);
    assert_eq!(
        c.state.last_configure_size,
        Some(first),
        "the window keeps the size it was first told: its first frame was right"
    );
    assert_eq!(
        a.state.last_configure_size,
        Some(first),
        "both windows tile at the same size"
    );
}
