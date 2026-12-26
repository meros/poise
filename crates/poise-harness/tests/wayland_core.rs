//! Core Tier 3 Wayland integration tests: tiling, glass extensions, layer-shell,
//! GTK4 protocols, DMA-BUF, fractional scale, session-lock, llvmpipe GLES rendering, and tabs.

use std::time::Duration;

use poise_config::PoiseConfig;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_math::Rect;
use poise_scene::EffectShape;
use tempfile::TempDir;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1;
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

#[test]
fn real_wayland_clients_tile_split_focus_and_close() {
    let comp = HeadlessCompositor::start(1280, 720);

    let outputs = comp.get_outputs();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].rect.width, 1280);
    assert_eq!(outputs[0].rect.height, 720);

    // Client 1 gets full 1280x720 configure.
    let mut c1 = WaylandTestClient::connect(&comp.wayland_socket);
    c1.open_toplevel("terminal-1", "foot");
    assert_eq!(c1.wait_for_size((1280, 720)), (1280, 720));

    // Client 2 triggers SplitH: both clients receive 640x720 configures!
    let mut c2 = WaylandTestClient::connect(&comp.wayland_socket);
    c2.open_toplevel("terminal-2", "foot");
    assert_eq!(c1.wait_for_size((640, 720)), (640, 720));
    assert_eq!(c2.wait_for_size((640, 720)), (640, 720));

    // Issue `split v` over SWAYSOCK, open Client 3 -> right half splits into 640x360 + 640x360!
    let split_reply = comp.run_command("split v");
    assert!(split_reply.contains("\"success\": true"));

    let mut c3 = WaylandTestClient::connect(&comp.wayland_socket);
    c3.open_toplevel("terminal-3", "foot");
    assert_eq!(c2.wait_for_size((640, 360)), (640, 360));
    assert_eq!(c3.wait_for_size((640, 360)), (640, 360));

    // Verify GET_TREE reports all 3 windows with expected structure.
    let tree = comp.get_tree();
    assert_eq!(tree.node_type, "root");
    // The scratchpad output comes first, as in sway.
    assert_eq!(tree.nodes[1].nodes[0].nodes.len(), 2);

    // Toggle overview, click left tile (c1), verify non-destructive overview exits & focuses c1!
    let _ = comp.run_command("poise_overview");
    // c1 has the top-left tile of the overview grid.
    let pick = comp.run_command("poise_click 330 200");
    assert!(pick.contains("\"focused_window\": 1"), "{pick}");
    let workspaces = comp.get_workspaces();
    assert!(workspaces[0].focused);

    // Kill focused client via SWAYSOCK and verify xdg_toplevel.close arrives!
    let _ = comp.run_command("kill");
    c1.pump(Duration::from_millis(120));
    assert!(
        c1.state.close_requested,
        "c1 should have received xdg_toplevel.close"
    );
}

#[test]
fn posture_glass_surface_extensions_work_end_to_end() {
    let comp = HeadlessCompositor::start(1280, 720);

    // Push posture-style liquid glass material over SWAYSOCK `layer_effects`.
    let cmd = r#"layer_effects "posture-bar" "liquid_glass enable; liquid_glass_surface droplet; liquid_glass_refraction 1.50; liquid_glass_frost_radius 18.0; liquid_glass_fill_color #32302f; liquid_glass_fill_alpha 0.50""#;
    let reply = comp.run_command(cmd);
    assert!(
        reply.contains("\"success\": true"),
        "layer_effects failed: {reply}"
    );

    // Connect a real Wayland layer-shell client in namespace "posture-bar"
    // and bind BOTH wlrfx_background_effect_shape_manager_v1 (v2) AND wp_alpha_modifier_v1!
    let mut bar = WaylandTestClient::connect(&comp.wayland_socket);
    assert!(
        bar.state.effect_shape_mgr.is_some(),
        "compositor must advertise wlrfx_background_effect_shape_manager_v1"
    );
    assert!(
        bar.state.alpha_mgr.is_some(),
        "compositor must advertise wp_alpha_modifier_v1"
    );

    bar.open_layer_surface("posture-bar");
    bar.set_feathered_effect_shapes(&[EffectShape {
        rect: Rect::new(8.0, 4.0, 384.0, 40.0),
        radii: [16.0, 16.0, 16.0, 16.0],
        feather: 4.5,
    }]);
    bar.set_alpha_multiplier(0.75);
    bar.commit_surface();

    let inspect_json = comp.run_command("poise_inspect_glass");
    let inspect: serde_json::Value =
        serde_json::from_str(&inspect_json).expect("valid inspect json");

    let resolved = inspect["resolved_glass"]
        .as_array()
        .expect("resolved_glass array");
    assert_eq!(
        resolved.len(),
        1,
        "expected 1 resolved glass surface: {inspect_json}"
    );
    assert_eq!(resolved[0]["shape_count"], 1);
    assert_eq!(resolved[0]["surface_kind"], "droplet");
    let alpha = resolved[0]["effective_alpha"].as_f64().unwrap();
    assert!(
        (alpha - 0.75).abs() < 0.02,
        "expected alpha ~0.75, got {alpha}"
    );
    let feather = resolved[0]["shapes"][0]["feather"].as_f64().unwrap();
    assert!(
        (feather - 4.5).abs() < 0.05,
        "expected feather ~4.5, got {feather}"
    );

    // Sending explicit empty shapes clears the background effect without destroying the surface!
    bar.set_feathered_effect_shapes(&[]);
    bar.commit_surface();
    let after_clear: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_inspect_glass")).unwrap();
    assert_eq!(after_clear["resolved_glass"].as_array().unwrap().len(), 0);
}

/// The x of every glass shape Poise draws now.
fn glass_xs(comp: &HeadlessCompositor) -> Vec<f64> {
    let json = comp.run_command("poise_inspect_glass");
    let inspect: serde_json::Value = serde_json::from_str(&json).expect("valid inspect json");
    inspect["resolved_glass"]
        .as_array()
        .expect("resolved_glass array")
        .iter()
        .flat_map(|g| g["shapes"].as_array().expect("shapes").clone())
        .map(|s| s["rect"]["x"].as_f64().expect("shape x"))
        .collect()
}

/// A client with one card at `x` on a 400 px wide layer surface, hidden again.
fn hidden_card_at(x: f32) -> (HeadlessCompositor, WaylandTestClient) {
    let comp = HeadlessCompositor::start(1280, 720);
    let reply = comp.run_command(r#"layer_effects "panel" "liquid_glass enable""#);
    assert!(reply.contains("\"success\": true"), "{reply}");
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_layer_surface("panel");
    client.set_feathered_effect_shapes(&[card_at(x)]);
    client.set_alpha_multiplier(1.0);
    client.commit_solid_shm_buffer(0x8032_302F);
    assert_eq!(glass_xs(&comp), vec![f64::from(x)]);
    client.set_alpha_multiplier(0.0);
    client.commit_surface();
    client.hide_layer_surface();
    assert!(glass_xs(&comp).is_empty());
    (comp, client)
}

fn card_at(x: f32) -> EffectShape {
    EffectShape {
        rect: Rect::new(x, 4.0, 100.0, 40.0),
        radii: [16.0; 4],
        feather: 1.0,
    }
}

/// posture's Helm, closed on a big screen and opened on a small one: its fade had begun before
/// the first buffer, and Poise drew the glass where the card was on the big screen.
#[test]
fn a_surface_shown_again_elsewhere_has_no_glass_at_the_old_place() {
    let (comp, mut client) = hidden_card_at(240.0);

    client.show_layer_surface_again("panel", (200, 48));
    client.set_alpha_multiplier(0.8);
    client.commit_surface();
    assert!(glass_xs(&comp).is_empty(), "glass before the first buffer");

    client.set_feathered_effect_shapes(&[card_at(50.0)]);
    client.commit_solid_shm_buffer(0x8032_302F);
    assert_eq!(glass_xs(&comp), vec![50.0]);
}

/// A client sends its shapes when they change only: opened again where it was, it sends none.
#[test]
fn a_surface_shown_again_at_the_same_place_keeps_its_glass() {
    let (comp, mut client) = hidden_card_at(240.0);

    client.show_layer_surface_again("panel", (400, 48));
    client.set_alpha_multiplier(0.8);
    client.commit_surface();
    assert!(glass_xs(&comp).is_empty(), "glass before the first buffer");

    client.commit_solid_shm_buffer(0x8032_302F);
    assert_eq!(glass_xs(&comp), vec![240.0]);
}

#[test]
fn swaysock_subscribe_receives_workspace_events() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut sub = comp.ipc();
    let reply = sub.subscribe(&["workspace"]).expect("subscribe");
    assert!(reply.contains("\"success\": true"));

    let _ = comp.run_command("workspace 2");
    let ev = sub.next_event().expect("workspace event");
    let body = ev.payload_str().expect("utf8");
    assert!(
        body.contains("\"name\": \"2\""),
        "unexpected event payload: {body}"
    );
}

/// Home Manager's sway startup line holds the session open with `swaymsg -mt subscribe '[]'`:
/// like Sway, an empty subscription is answered at once and keeps the connection, which can
/// subscribe again later.
#[test]
fn swaysock_empty_subscribe_replies_and_keeps_the_connection() {
    let comp = HeadlessCompositor::start(1280, 720);
    // swaymsg waits 3 s for a reply; this answer must come well within it.
    let mut sub =
        poise_ipc::IpcClient::connect_with_timeout(&comp.ipc_socket, Duration::from_secs(1))
            .expect("connect SWAYSOCK");
    let reply = sub.subscribe(&[]).expect("reply to subscribe []");
    assert_eq!(reply, r#"{"success": true}"#);

    let reply = sub.subscribe(&["workspace"]).expect("subscribe again");
    assert_eq!(reply, r#"{"success": true}"#);
    let _ = comp.run_command("workspace 2");
    let ev = sub.next_event().expect("workspace event");
    assert!(ev.payload_str().expect("utf8").contains("\"name\": \"2\""));
}

#[test]
fn gtk4_protocols_dmabuf_decoration_viewporter_fractional_scale_and_subsurfaces() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);

    assert!(
        client.state.dmabuf.is_some(),
        "compositor must advertise zwp_linux_dmabuf_v1"
    );
    assert!(
        client.state.decoration_mgr.is_some(),
        "compositor must advertise zxdg_decoration_manager_v1"
    );
    assert!(
        client.state.viewporter.is_some(),
        "compositor must advertise wp_viewporter"
    );
    assert!(
        client.state.fractional_scale_mgr.is_some(),
        "compositor must advertise wp_fractional_scale_manager_v1"
    );
    assert!(
        client.state.subcompositor.is_some(),
        "compositor must advertise wl_subcompositor"
    );

    client.open_toplevel("gtk-app", "posture");
    client.request_decoration();
    assert_eq!(
        client.state.decoration_mode,
        Some(zxdg_toplevel_decoration_v1::Mode::ServerSide)
    );

    client.bind_fractional_scale();
    assert_eq!(client.state.preferred_scale_120, Some(120));

    client.set_viewport((0.0, 0.0, 640.0, 360.0), (1280, 720));
    client.attach_child_subsurface(16, 12, 64, 32);

    let inspect: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_inspect_glass")).expect("inspect json");
    let surfaces = inspect["surfaces"].as_array().expect("surfaces array");
    assert!(
        surfaces.iter().any(|s| s["subsurface_count"] == 1),
        "expected parent surface to track 1 child subsurface: {inspect}"
    );
    assert!(
        surfaces.iter().any(|s| !s["viewport_dst"].is_null()),
        "expected wp_viewporter dst to be recorded: {inspect}"
    );
}

#[test]
fn layer_shell_geometry_exclusive_zone_keyboard_interactivity_and_input_clipping() {
    let comp = HeadlessCompositor::start(1280, 720);

    // Open a tiled window taking full 1280x720 initially.
    let mut win = WaylandTestClient::connect(&comp.wayland_socket);
    win.open_toplevel("terminal", "alacritty");
    assert_eq!(win.wait_for_size((1280, 720)), (1280, 720));

    // Open a posture top bar (height=40, margin.top=6, exclusive_zone=40) with a centered
    // pill input_region (x=400..880) so clicks outside the pill pass through.
    let mut bar = WaylandTestClient::connect(&comp.wayland_socket);
    bar.open_layer_surface_configured(
        zwlr_layer_shell_v1::Layer::Top,
        "posture-bar",
        zwlr_layer_surface_v1::Anchor::Top
            | zwlr_layer_surface_v1::Anchor::Left
            | zwlr_layer_surface_v1::Anchor::Right,
        (6, 0, 0, 0),
        (0, 40),
        40,
        zwlr_layer_surface_v1::KeyboardInteractivity::OnDemand,
        Some(&[(400, 0, 480, 40)]),
    );

    // Exclusive zone (40 + 6 = 46px) must shrink WmState::usable_area and re-configure `win`!
    assert_eq!(win.wait_for_size((1280, 674)), (1280, 674));

    let inspect: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_inspect_layers")).expect("layers json");
    assert_eq!(inspect["usable_area"]["y"].as_f64().unwrap().round(), 46.0);
    assert_eq!(inspect["usable_area"]["h"].as_f64().unwrap().round(), 674.0);

    // Clicking inside bar's pill input region (500, 20) gives OnDemand keyboard focus to bar!
    let click_bar: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_click 500 20")).unwrap();
    assert_eq!(click_bar[0]["focused_layer"], "posture-bar");

    // Clicking outside bar's pill input region (50, 20) passes through and clears layer focus!
    let click_outside: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_click 50 20")).unwrap();
    assert!(click_outside[0]["focused_layer"].is_null());

    // Open a posture-helm Overlay with KeyboardInteractivity::Exclusive -> immediately steals focus!
    let mut helm = WaylandTestClient::connect(&comp.wayland_socket);
    helm.open_layer_surface_configured(
        zwlr_layer_shell_v1::Layer::Overlay,
        "posture-helm",
        zwlr_layer_surface_v1::Anchor::Top
            | zwlr_layer_surface_v1::Anchor::Bottom
            | zwlr_layer_surface_v1::Anchor::Left
            | zwlr_layer_surface_v1::Anchor::Right,
        (0, 0, 0, 0),
        (0, 0),
        -1,
        zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive,
        None,
    );
    let with_helm: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_inspect_layers")).unwrap();
    assert_eq!(with_helm["keyboard_focus_layer"], "posture-helm");

    // Destroying helm returns keyboard focus cleanly to the tiled window.
    helm.destroy_layer_surface();
    let after_helm: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_inspect_layers")).unwrap();
    assert!(after_helm["keyboard_focus_layer"].is_null());
}

#[test]
fn layer_shell_exclusive_zone_reserves_bar_space_for_tiled_windows() {
    let comp = HeadlessCompositor::start(1280, 720);

    let mut bar = WaylandTestClient::connect(&comp.wayland_socket);
    bar.open_layer_surface_anchored(
        "posture-bar",
        zwlr_layer_surface_v1::Anchor::Top
            | zwlr_layer_surface_v1::Anchor::Left
            | zwlr_layer_surface_v1::Anchor::Right,
        0,
        40,
        40,
    );

    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("alacritty", "Alacritty");
    assert_eq!(app.wait_for_size((1280, 680)), (1280, 680));
}

#[test]
fn daily_driver_protocols_and_session_lock_work_end_to_end() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);

    for required in [
        "zxdg_decoration_manager_v1",
        "zwlr_layer_shell_v1",
        "wlrfx_background_effect_shape_manager_v1",
        "poise_window_view_manager_v1",
        "wp_alpha_modifier_v1",
        "ext_session_lock_manager_v1",
        "ext_idle_notifier_v1",
        "ext_foreign_toplevel_list_v1",
        "wp_single_pixel_buffer_manager_v1",
        "wp_viewporter",
        "wp_fractional_scale_manager_v1",
        "wp_cursor_shape_manager_v1",
        "xdg_activation_v1",
    ] {
        assert!(
            client
                .state
                .advertised_globals
                .iter()
                .any(|g| g == required),
            "missing required daily-driver Wayland global `{required}`"
        );
    }

    let qh = client.queue.handle();
    let lock = client
        .state
        .session_lock_mgr
        .as_ref()
        .expect("session_lock_mgr")
        .lock(&qh, ());
    client.state.session_lock = Some(lock);
    client.pump(Duration::from_millis(120));
    assert!(
        client.state.session_locked_event,
        "session must confirm locked"
    );

    let inspect: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_inspect_glass")).unwrap();
    assert_eq!(inspect["locked"], true);

    if let Some(lock) = client.state.session_lock.take() {
        lock.unlock_and_destroy();
    }
    client.pump(Duration::from_millis(80));
    let inspect2: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_inspect_glass")).unwrap();
    assert_eq!(inspect2["locked"], false);
}

#[test]
fn sway_ipc_daily_driver_queries_and_nop_binding_events() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("config");
    let mode = "mode \"posture-jump\" {\nbindsym Escape mode default\n}\n";
    std::fs::write(&path, mode).expect("write the config");
    let comp = HeadlessCompositor::start_with_config_file(1280, 720, path);

    let mut ipc = comp.ipc();
    let inputs = ipc
        .send(poise_ipc::MessageType::GetInputs, &[])
        .expect("get_inputs");
    assert!(inputs.payload_str().unwrap().contains("keyboard"));

    let seats = ipc
        .send(poise_ipc::MessageType::GetSeats, &[])
        .expect("get_seats");
    assert!(seats.payload_str().unwrap().contains("seat0"));

    let entered = comp.run_command("mode posture-jump");
    assert!(entered.contains("\"success\": true"), "{entered}");
    // A mode that the config does not have fails, and the one in force stays.
    let unknown = comp.run_command("mode no-such-mode");
    assert!(unknown.contains("\"success\": false"), "{unknown}");
    let state = ipc
        .send(poise_ipc::MessageType::GetBindingState, &[])
        .expect("get_binding_state");
    assert!(state.payload_str().unwrap().contains("posture-jump"));

    // posture's Meta+Tab workspace switcher drives the row with `workspace_transform`.
    let tx_ok = comp.run_command(r#"workspace_transform "1" 0.8 0.85 -1061 0"#);
    assert!(
        tx_ok.contains("\"success\": true"),
        "workspace_transform must succeed over SWAYSOCK: {tx_ok}"
    );
    let tx_reset = comp.run_command(r#"workspace_transform current 1 1 0 0"#);
    assert!(
        tx_reset.contains("\"success\": true"),
        "workspace_transform reset must succeed: {tx_reset}"
    );
    let tx_missing = comp.run_command(r#"workspace_transform "no-such-ws" 0.8 1 0 0"#);
    assert!(
        tx_missing.contains("\"success\": false"),
        "unknown workspace must fail cleanly: {tx_missing}"
    );

    let mut sub = comp.ipc();
    assert!(sub.subscribe(&["binding"]).unwrap().contains("true"));
    let _ = comp.run_command("nop posture toggle");
    let ev = sub.next_event().expect("binding event");
    assert!(ev.payload_str().unwrap().contains("nop posture toggle"));
}

#[test]
fn dmabuf_and_fractional_scale_protocols_work_end_to_end() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.pump(Duration::from_millis(60));
    assert!(
        client.state.dmabuf.is_some(),
        "compositor must advertise zwp_linux_dmabuf_v1"
    );
    assert!(
        !client.state.dmabuf_formats.is_empty(),
        "zwp_linux_dmabuf_v1 must advertise DRM fourcc formats"
    );
    assert!(
        client.state.fractional_scale_mgr.is_some(),
        "compositor must advertise wp_fractional_scale_manager_v1"
    );

    client.open_toplevel("scaled-app", "demo");
    client.bind_fractional_scale();
    assert_eq!(
        client.state.preferred_scale_120,
        Some(120),
        "initial scale 1.0 => 120/120"
    );

    let reply = comp.run_command("poise_set_scale 1.5");
    assert!(reply.contains("\"success\": true"));
    client.pump(Duration::from_millis(80));
    assert_eq!(
        client.state.preferred_scale_120,
        Some(180),
        "scale 1.5 => 180/120"
    );

    let inspect: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_inspect_v2")).unwrap();
    assert_eq!(inspect["dmabuf_enabled"], true);
    assert_eq!(inspect["fractional_scale_enabled"], true);
    assert_eq!(inspect["outputs"][0]["scale"], 1.5);
}

#[test]
fn session_lock_protocol_locks_configures_rejects_duplicate_and_unlocks() {
    let comp = HeadlessCompositor::start(1280, 720);

    let mut locker = WaylandTestClient::connect(&comp.wayland_socket);
    assert!(
        locker.state.session_lock_mgr.is_some(),
        "compositor must advertise ext_session_lock_manager_v1"
    );
    assert!(locker.state.output.is_some(), "wl_output bound");

    let qh = locker.queue.handle();
    let lock = locker
        .state
        .session_lock_mgr
        .as_ref()
        .unwrap()
        .lock(&qh, ());
    let lock_wl_surface = locker
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let lock_surface = lock.get_lock_surface(
        &lock_wl_surface,
        locker.state.output.as_ref().unwrap(),
        &qh,
        (),
    );
    locker.state.surface = Some(lock_wl_surface);
    locker.state.session_lock = Some(lock);
    locker.state.lock_surface = Some(lock_surface);

    locker.pump(Duration::from_millis(120));
    assert!(
        locker.state.session_locked_event,
        "lock client must receive ext_session_lock_v1.locked"
    );
    let (serial, w, h) = locker
        .state
        .pending_lock_configure
        .take()
        .expect("lock surface must receive configure(1280, 720)");
    assert_eq!((w, h), (1280, 720));
    locker
        .state
        .lock_surface
        .as_ref()
        .unwrap()
        .ack_configure(serial);
    locker.commit_solid_shm_buffer(0xFF10_1014);

    let inspect_locked: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_inspect_v2")).unwrap();
    assert_eq!(inspect_locked["session_locked"], true);
    assert_eq!(inspect_locked["lock_surface_count"], 1);

    let mut intruder = WaylandTestClient::connect(&comp.wayland_socket);
    let iqh = intruder.queue.handle();
    let dup_lock = intruder
        .state
        .session_lock_mgr
        .as_ref()
        .unwrap()
        .lock(&iqh, ());
    intruder.state.session_lock = Some(dup_lock);
    intruder.pump(Duration::from_millis(80));
    assert!(
        intruder.state.session_finished_event,
        "duplicate lock request must be rejected with ext_session_lock_v1.finished"
    );
    assert!(!intruder.state.session_locked_event);

    locker
        .state
        .session_lock
        .take()
        .unwrap()
        .unlock_and_destroy();
    locker.pump(Duration::from_millis(80));
    let inspect_unlocked: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_inspect_v2")).unwrap();
    assert_eq!(inspect_unlocked["session_locked"], false);
    assert_eq!(inspect_unlocked["lock_surface_count"], 0);
}

#[test]
fn tier3_real_wayland_clients_render_tiled_overview_and_glass_via_llvmpipe() {
    let mut cfg = PoiseConfig::default();
    cfg.layout.inner_gap = 8.0;
    cfg.layout.outer_gap = 10.0;
    cfg.appearance.border_width = 3.0;
    cfg.appearance.corner_radius = 10.0;
    cfg.appearance.animate_layout = false;

    let comp = HeadlessCompositor::start_with_gles(640, 360, cfg, true);
    let out_dir = TempDir::new().expect("temp capture dir");

    let mut c1 = WaylandTestClient::connect(&comp.wayland_socket);
    c1.open_toplevel("client-one", "demo.one");
    let mut c2 = WaylandTestClient::connect(&comp.wayland_socket);
    c2.open_toplevel("client-two", "demo.two");
    assert!(comp.run_command("split v").contains("\"success\": true"));
    let mut c3 = WaylandTestClient::connect(&comp.wayland_socket);
    c3.open_toplevel("client-three", "demo.three");

    let make_striped = |w: u32, h: u32, a: [u8; 4], b: [u8; 4]| -> Vec<u8> {
        let mut buf = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let px = if ((x + y) / 14).is_multiple_of(2) {
                    a
                } else {
                    b
                };
                buf.extend_from_slice(&px);
            }
        }
        buf
    };

    c1.commit_rgba_shm_buffer(
        300,
        340,
        &make_striped(300, 340, [48, 84, 152, 255], [26, 44, 86, 255]),
    );
    c2.commit_rgba_shm_buffer(
        300,
        166,
        &make_striped(300, 166, [186, 92, 68, 255], [108, 48, 36, 255]),
    );
    c3.commit_rgba_shm_buffer(
        300,
        166,
        &make_striped(300, 166, [66, 156, 118, 255], [34, 86, 66, 255]),
    );
    // Each window answers the configure that the next one's arrival sent it: the layout applies
    // then, all at once (the settle rule).
    for c in [&mut c1, &mut c2, &mut c3] {
        c.pump(Duration::from_millis(20));
    }

    let tiled_png = out_dir.path().join("tier3-tiled.png");
    let (tiled_frame, tiled_meta) = comp.capture_png(&tiled_png);
    assert_eq!(tiled_frame.width, 640);
    assert_eq!(tiled_frame.height, 360);
    assert!(
        tiled_meta["draw_op_count"].as_u64().unwrap_or(0) >= 6,
        "expected borders + 3 surfaces in draw_op_count: {tiled_meta}"
    );
    let left_mean = tiled_frame.region_mean_rgb(Rect::new(40.0, 40.0, 200.0, 200.0));
    let tr_mean = tiled_frame.region_mean_rgb(Rect::new(360.0, 40.0, 200.0, 100.0));
    let br_mean = tiled_frame.region_mean_rgb(Rect::new(360.0, 220.0, 200.0, 100.0));
    assert!(
        left_mean[2] > left_mean[0],
        "left tile should be blue: {left_mean:?}"
    );
    assert!(
        tr_mean[0] > tr_mean[2],
        "top-right tile should be warm red: {tr_mean:?}"
    );
    assert!(
        br_mean[1] > br_mean[0],
        "bottom-right tile should be emerald: {br_mean:?}"
    );

    let fx_cmd = r#"layer_effects "posture-hud" "liquid_glass enable; liquid_glass_surface droplet; liquid_glass_frost_radius 18.0; liquid_glass_refraction 1.52; liquid_glass_fill_color #202634; liquid_glass_fill_alpha 0.30""#;
    assert!(comp.run_command(fx_cmd).contains("\"success\": true"));

    let mut hud = WaylandTestClient::connect(&comp.wayland_socket);
    hud.open_layer_surface_configured(
        zwlr_layer_shell_v1::Layer::Overlay,
        "posture-hud",
        zwlr_layer_surface_v1::Anchor::Top
            | zwlr_layer_surface_v1::Anchor::Bottom
            | zwlr_layer_surface_v1::Anchor::Left
            | zwlr_layer_surface_v1::Anchor::Right,
        (0, 0, 0, 0),
        (0, 0),
        -1,
        zwlr_layer_surface_v1::KeyboardInteractivity::None,
        None,
    );
    let glass_card = Rect::new(150.0, 110.0, 340.0, 140.0);
    hud.set_feathered_effect_shapes(&[EffectShape {
        rect: glass_card,
        radii: [20.0; 4],
        feather: 3.0,
    }]);
    hud.set_alpha_multiplier(0.92);
    hud.commit_rgba_shm_buffer(640, 360, &vec![0u8; 640 * 360 * 4]);

    let glass_png = out_dir.path().join("tier3-glass.png");
    let (glass_frame, glass_meta) = comp.capture_png(&glass_png);
    assert_eq!(glass_meta["liquid_glass_passes"].as_u64(), Some(1));

    let interior = Rect::new(190.0, 140.0, 110.0, 80.0);
    let std_before = tiled_frame.region_luma_stddev(interior);
    let std_after = glass_frame.region_luma_stddev(interior);
    assert!(
        std_after < std_before * 0.78,
        "expected Tier 3 glass card to frost backdrop: before={std_before:.2}, after={std_after:.2}"
    );

    assert!(
        comp.run_command("poise_overview")
            .contains("\"success\": true")
    );
    let overview_png = out_dir.path().join("tier3-overview.png");
    let (overview_frame, overview_meta) = comp.capture_png(&overview_png);
    // The overview scales the live windows themselves. Beside the empty last place they are below
    // half their size, so each of the three is made smaller in steps.
    assert_eq!(
        overview_meta["mipmap_passes"].as_u64(),
        Some(3),
        "{overview_meta}"
    );
    assert!(
        overview_meta["draw_op_count"].as_u64() >= Some(3),
        "the overview should draw the three windows: {overview_meta}"
    );
    let margin = overview_frame.pixel(12, 12);
    assert!(
        margin[0] < 64 && margin[1] < 64 && margin[2] < 72,
        "the overview's margin should show the dark desktop, not a window: {margin:?}"
    );
}

#[test]
fn tabbed_mode_layout_deco_rect_click_switch_and_navigation() {
    let comp = HeadlessCompositor::start(1280, 720);

    let mut c1 = WaylandTestClient::connect(&comp.wayland_socket);
    c1.open_toplevel("Editor", "nvim");
    assert_eq!(c1.wait_for_size((1280, 720)), (1280, 720));

    let mut c2 = WaylandTestClient::connect(&comp.wayland_socket);
    c2.open_toplevel("Terminal", "foot");
    assert_eq!(c2.wait_for_size((640, 720)), (640, 720));

    let mut c3 = WaylandTestClient::connect(&comp.wayland_socket);
    c3.open_toplevel("Browser", "firefox");

    // Puts the windows of the workspace into one tabbed container, as in sway.
    let layout_res: serde_json::Value =
        serde_json::from_str(&comp.run_command("layout tabbed")).unwrap();
    assert_eq!(layout_res[0]["success"], true);

    // Windows inside tabbed mode must be configured with the 34 px of the tab strip reserved at the top.
    assert_eq!(c3.wait_for_size((1280, 686)), (1280, 686));

    // Verify Sway IPC get_tree reports layout=tabbed, accurate deco_rect, and visibility.
    let tree = comp.get_tree();
    let tabs = &tree.nodes[1].nodes[0].nodes[0];
    assert_eq!(tabs.layout, "tabbed");
    assert_eq!(tabs.nodes.len(), 3);
    for tab in &tabs.nodes {
        assert_eq!(tab.deco_rect.height, 34);
        assert!(tab.deco_rect.width > 400);
    }
    assert_eq!(tabs.nodes[0].visible, Some(false));
    assert_eq!(tabs.nodes[1].visible, Some(false));
    assert_eq!(tabs.nodes[2].visible, Some(true));
    assert!(tabs.nodes[2].focused);

    // Click the first (inactive) tab slot in the top tab bar -> switches active tab to "Editor"!
    let click_res: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_click 120 13")).unwrap();
    assert_eq!(click_res[0]["success"], true);

    let tree_after_click = comp.get_tree();
    let tabs_after_click = &tree_after_click.nodes[1].nodes[0].nodes[0].nodes;
    assert_eq!(tabs_after_click[0].name.as_deref(), Some("Editor"));
    assert_eq!(tabs_after_click[0].visible, Some(true));
    assert!(tabs_after_click[0].focused);
    assert_eq!(tabs_after_click[2].visible, Some(false));

    // `focus next` moves to "Terminal", and `focus right` twice wraps back to "Editor".
    comp.run_command("focus next");
    let tree_next = comp.get_tree();
    assert!(tree_next.nodes[1].nodes[0].nodes[0].nodes[1].focused);

    comp.run_command("focus right");
    comp.run_command("focus right");
    let tree_wrap = comp.get_tree();
    assert!(tree_wrap.nodes[1].nodes[0].nodes[0].nodes[0].focused);
}

#[test]
fn fullscreen_hides_the_bar_also_for_a_group_of_windows() {
    let comp = HeadlessCompositor::start(1280, 720);
    let across = zwlr_layer_surface_v1::Anchor::Top
        | zwlr_layer_surface_v1::Anchor::Left
        | zwlr_layer_surface_v1::Anchor::Right;

    let mut bar = WaylandTestClient::connect(&comp.wayland_socket);
    bar.open_layer_surface_configured(
        zwlr_layer_shell_v1::Layer::Top,
        "bar",
        across,
        (0, 0, 0, 0),
        (0, 40),
        40,
        zwlr_layer_surface_v1::KeyboardInteractivity::OnDemand,
        None,
    );
    let mut osd = WaylandTestClient::connect(&comp.wayland_socket);
    osd.open_layer_surface_configured(
        zwlr_layer_shell_v1::Layer::Overlay,
        "osd",
        across,
        (100, 0, 0, 0),
        (0, 40),
        0,
        zwlr_layer_surface_v1::KeyboardInteractivity::None,
        None,
    );
    let mut left = WaylandTestClient::connect(&comp.wayland_socket);
    left.open_toplevel("left", "foot");
    let mut right = WaylandTestClient::connect(&comp.wayland_socket);
    right.open_toplevel("right", "foot");
    assert_eq!(left.wait_for_size((640, 680)), (640, 680));

    let visible = |namespace: &str| {
        let layers: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_inspect_layers")).expect("layers json");
        layers["layers"]
            .as_array()
            .expect("layers")
            .iter()
            .find(|l| l["namespace"] == namespace)
            .and_then(|l| l["visible"].as_bool())
            .expect("layer")
    };
    // The bar lies below the window from the start, and hides once the app has answered.
    let under_the_window = || poise_harness::wait::wait_for("the bar hides", || !visible("bar"));
    let click_bar = || -> serde_json::Value {
        serde_json::from_str(&comp.run_command("poise_click 100 20")).expect("click json")
    };
    assert!(visible("bar"));
    assert_eq!(click_bar()[0]["focused_layer"], "bar");

    // One window.
    comp.run_command("fullscreen");
    assert_eq!(right.wait_for_size((1280, 720)), (1280, 720));
    under_the_window();
    assert!(visible("osd"), "overlays stay above fullscreen");
    assert!(click_bar()[0]["focused_layer"].is_null());
    comp.run_command("fullscreen");
    assert!(visible("bar"));

    // Everything on the workspace, side by side.
    comp.run_command("focus parent");
    comp.run_command("fullscreen");
    assert_eq!(left.wait_for_size((640, 720)), (640, 720));
    assert_eq!(right.wait_for_size((640, 720)), (640, 720));
    under_the_window();

    // A launcher that takes the keyboard shows above it.
    let mut launcher = WaylandTestClient::connect(&comp.wayland_socket);
    launcher.open_layer_surface_configured(
        zwlr_layer_shell_v1::Layer::Top,
        "launcher",
        across,
        (200, 0, 0, 0),
        (0, 40),
        0,
        zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive,
        None,
    );
    assert!(visible("launcher"));
    launcher.destroy_layer_surface();

    // Another workspace has its bar, and it comes back when fullscreen ends.
    comp.run_command("workspace 9");
    assert!(visible("bar"));
    comp.run_command("workspace back_and_forth");
    under_the_window();
    comp.run_command("fullscreen");
    assert_eq!(left.wait_for_size((640, 680)), (640, 680));
    assert!(visible("bar"));
}
