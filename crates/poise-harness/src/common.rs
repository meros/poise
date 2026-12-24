//! What several tests set up or look up in the same way.

use std::fs::OpenOptions;
use std::os::fd::OwnedFd;
use std::time::Duration;

use poise_config::PoiseConfig;
use poise_ipc::IpcTreeNode;
use serde_json::Value;
use smithay::backend::drm::DrmDeviceFd;
use smithay::utils::DeviceFd;
use wayland_client::protocol::wl_surface::WlSurface;

use crate::{HeadlessCompositor, WaylandTestClient, wait};

/// Run a command that must succeed.
pub fn run(comp: &HeadlessCompositor, command: &str) {
    let reply = comp.run_command(command);
    assert!(!reply.contains("\"success\": false"), "{command}: {reply}");
}

/// Lock the session with a new client, which draws its lock surface.
pub fn lock(comp: &HeadlessCompositor) -> WaylandTestClient {
    let mut locker = WaylandTestClient::connect(&comp.wayland_socket);
    let qh = locker.queue.handle();
    let state = &mut locker.state;
    let lock = state.session_lock_mgr.as_ref().unwrap().lock(&qh, ());
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let lock_surface = lock.get_lock_surface(&surface, state.output.as_ref().unwrap(), &qh, ());
    state.surface = Some(surface);
    state.session_lock = Some(lock);
    state.lock_surface = Some(lock_surface);
    assert!(
        locker.pump_until(|s| s.session_locked_event && s.pending_lock_configure.is_some()),
        "session must lock"
    );
    let (serial, _, _) = locker.state.pending_lock_configure.take().unwrap();
    locker
        .state
        .lock_surface
        .as_ref()
        .unwrap()
        .ack_configure(serial);
    locker.commit_solid_shm_buffer(0xFF10_1014);
    locker
}

/// Unlock the session that `locker` locked.
pub fn unlock(locker: &mut WaylandTestClient) {
    locker
        .state
        .session_lock
        .take()
        .unwrap()
        .unlock_and_destroy();
    locker.pump(Duration::from_millis(60));
}

/// Where the pointer finds `surface`'s local (0, 0), in global logical coordinates: move to
/// `global` (which must be over the surface) and read the surface-local enter position.
pub fn surface_origin_at(
    comp: &HeadlessCompositor,
    client: &mut WaylandTestClient,
    surface: &WlSurface,
    global: (f64, f64),
) -> (f64, f64) {
    run(comp, "poise_motion_abs 1 1");
    client.pump(std::time::Duration::from_millis(20));
    client.state.pointer_enters.clear();
    run(comp, &format!("poise_motion_abs {} {}", global.0, global.1));
    assert!(
        client.pump_until(|s| s.pointer_enters.iter().any(|(s, ..)| s == surface)),
        "the pointer at {global:?} must be over the surface; enters: {:?}",
        client.state.pointer_enters
    );
    let (_, x, y) = client
        .state
        .pointer_enters
        .iter()
        .rev()
        .find(|(s, ..)| s == surface)
        .unwrap()
        .clone();
    (global.0 - x, global.1 - y)
}

/// No gaps, borders, round corners or layout animation: a window fills its tile at once.
pub fn flat_config() -> PoiseConfig {
    let mut config = PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.border_width = 0.0;
    config.appearance.corner_radius = 0.0;
    config.appearance.animate_layout = false;
    config
}

/// No Xwayland and no layout animation.
pub fn still_config() -> PoiseConfig {
    let mut cfg = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    cfg.appearance.animate_layout = false;
    cfg
}

/// Two outputs side by side: HEADLESS-1 at scale 2 (focused) and DP-1 at scale 1.25.
pub fn two_scale_desk() -> HeadlessCompositor {
    let comp = HeadlessCompositor::start(2560, 1440);
    run(&comp, "poise_add_virtual_output DP-1 2560 1440");
    run(&comp, "output HEADLESS-1 scale 2 pos 0 0");
    run(&comp, "output DP-1 scale 1.25 pos 1280 0");
    wait::wait_for("the outputs to get their scales", || {
        let scales: Vec<f64> = comp
            .get_outputs()
            .iter()
            .map(|o| f64::from(o.scale))
            .collect();
        scales.contains(&2.0) && scales.contains(&1.25)
    });
    run(&comp, "focus output HEADLESS-1");
    comp
}

/// The first node of `app_id` at or below `node`, in the JSON of the tree.
fn find_node(node: &Value, app_id: &str) -> Option<Value> {
    if node["app_id"] == app_id {
        return Some(node.clone());
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(arr) = node[key].as_array() {
            for child in arr {
                if let Some(found) = find_node(child, app_id) {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Wait until the tree has a node of `app_id`.
pub fn wait_for_node(comp: &HeadlessCompositor, app_id: &str) -> Value {
    let mut patience = wait::Patience::new();
    loop {
        let tree = serde_json::to_value(comp.get_tree()).expect("tree");
        if let Some(node) = find_node(&tree, app_id) {
            return node;
        }
        assert!(!patience.exhausted(), "{app_id} did not appear in tree");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The first node of `app_id` at or below `node`.
pub fn find_app<'a>(node: &'a IpcTreeNode, app_id: &str) -> Option<&'a IpcTreeNode> {
    if node.app_id.as_deref() == Some(app_id) {
        return Some(node);
    }
    node.nodes
        .iter()
        .chain(&node.floating_nodes)
        .find_map(|n| find_app(n, app_id))
}

/// The GPU render node, or `None` on a machine without one.
pub fn render_node() -> Option<DrmDeviceFd> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/dri/renderD128")
        .ok()?;
    Some(DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file))))
}
