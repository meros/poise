//! The loop: what wakes it, what it does then, and that it sleeps otherwise. Under a shell that is
//! only for these tests. The i3 shell in the loop: `poise-harness/tests/i3_in_the_loop.rs`.

mod shell;

use std::io::Write as _;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;

use poise_buffer::Fence;
use poise_math::{Point, Rect};
use poise_scene::BufferHandle;
use poise_scene::SceneNodeKind;
use poise_types::WindowId;
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::protocol::Message;
use smithay::reexports::wayland_server::backend::{ClientId, Handle, ObjectData, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::single_pixel_buffer::SinglePixelBufferUserData;

use self::shell::TestShell;
use super::*;

fn make_test_runtime_and_state() -> (tempfile::TempDir, SharedRuntime, PoiseState) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let wl_sock = tmp.path().join("wayland-test.sock");
    let runtime = SharedRuntime::new(
        WaylandSocketSpec::ExplicitPath(wl_sock),
        &tmp.path().join("sway.sock"),
    )
    .expect("create shared runtime");
    let mut state = PoiseState::new(
        runtime.display.handle(),
        runtime.loop_handle.clone(),
        Box::new(TestShell::default()),
        runtime.wayland_label.clone(),
        "OUT-1",
        1280,
        720,
    );
    state.start_shell();
    (tmp, runtime, state)
}

fn shell(state: &mut PoiseState) -> &mut TestShell {
    state
        .shell
        .downcast_mut()
        .expect("the shell of these tests")
}

/// What the apps are told in a turn of the loop is out before the backend draws in it.
#[test]
fn apps_hear_before_the_frame_is_drawn() {
    use std::io::{Read, Write};

    struct Hooks {
        app: UnixStream,
        heard: Vec<u8>,
        turns: u32,
    }
    impl BackendLoopHooks for Hooks {
        fn on_start(&mut self, _: &mut PoiseState) {
            // `wl_display.sync` with callback 2.
            let words = [1_u32, 12 << 16, 2];
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
            self.app.write_all(&bytes).expect("the app asks");
        }
        fn post_dispatch(&mut self, _: &mut PoiseState) {
            self.turns += 1;
            let mut buf = [0; 256];
            if let Ok(n) = self.app.read(&mut buf) {
                self.heard.extend(&buf[..n]);
            }
        }
        fn next_wakeup(&self, _: &PoiseState) -> Option<Duration> {
            Some(Duration::from_millis(5))
        }
        fn should_stop(&self) -> bool {
            // The turn that read the request must have answered it before `post_dispatch`.
            !self.heard.is_empty() || self.turns > 200
        }
    }

    let (_tmp, runtime, mut state) = make_test_runtime_and_state();
    let (app, server) = UnixStream::pair().expect("a socket");
    app.set_nonblocking(true).expect("no waiting");
    state
        .display_handle
        .insert_client(server, Arc::new(PoiseClientState::default()))
        .expect("the app connects");
    let mut hooks = Hooks {
        app,
        heard: Vec::new(),
        turns: 0,
    };
    runtime.run(&mut state, &mut hooks).expect("the loop runs");
    assert!(
        !hooks.heard.is_empty(),
        "no answer in {} turns",
        hooks.turns
    );
    assert_eq!(hooks.turns, 1, "the answer came after a frame");
}

/// The shell says only of a press whether it takes the key; the engine keeps back its release.
#[test]
fn the_client_gets_the_release_of_the_presses_it_got() {
    use poise_shell::{Effects, KeyId, KeyReading, KeyReadings, Modifiers};
    let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
    shell(&mut state).takes = Some((Modifiers::SUPER, "q"));
    let (bound, free) = (KeyId::seat(24), KeyId::seat(25));
    let mut key = |id: KeyId, modifiers, key: &str, pressed| {
        let reading = KeyReading {
            modifiers,
            key: key.to_string(),
        };
        let readings = KeyReadings {
            binding: vec![reading.clone()],
            text: reading,
        };
        let mut fx = Effects::new();
        let forwarded = state.route_key(id, &readings, pressed, &mut fx);
        state.finish_key(fx);
        forwarded
    };
    assert!(!key(bound, Modifiers::SUPER, "q", true), "a binding");
    assert!(key(free, Modifiers::SUPER, "w", true), "no binding");
    // Super came up first: the release reads as a plain q, and is still the binding's.
    assert!(!key(bound, Modifiers::NONE, "q", false));
    assert!(key(free, Modifiers::NONE, "w", false));
    // The next press of the same key is a new one.
    assert!(key(bound, Modifiers::NONE, "q", true));
    assert!(key(bound, Modifiers::NONE, "q", false));
}

/// An output command waits for the backend. A screen plugged in or out meanwhile lays the
/// outputs out again with what the command sets; a reload goes back to the config.
#[test]
fn a_hotplug_keeps_an_output_command_that_waits_and_a_reload_drops_it() {
    use poise_types::OutputDirective;
    let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
    state.process_virtual_output_requests();
    let position = |state: &PoiseState| {
        let set = state.output_mgmt.overrides.get("OUT-1");
        (
            set.and_then(|o| o.position),
            state.output_mgmt.heads["OUT-1"].position,
        )
    };

    state.request_output_directives("OUT-1", &[OutputDirective::Position { x: 600, y: 40 }]);
    state.request_output_reconcile();
    state.process_virtual_output_requests();
    assert_eq!(position(&state), (Some((600, 40)), (600, 40)), "hotplug");

    state.request_output_directives("OUT-1", &[OutputDirective::Position { x: 10, y: 10 }]);
    state.reload_outputs();
    state.process_virtual_output_requests();
    assert_eq!(position(&state), (None, (0, 0)), "reload");
}

/// With the lid closed a reload does not light the screen that a binding turned off.
#[test]
fn a_reload_leaves_the_screen_of_a_closed_lid_off() {
    use poise_shell::config::OutputConfig;
    let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
    state.process_virtual_output_requests();
    let entry = |enabled| {
        let mut o = OutputConfig::named("OUT-1");
        o.enabled = enabled;
        std::collections::BTreeMap::from([("OUT-1".to_owned(), o)])
    };
    // Not by a command: Poise refuses to turn its only output off.
    let set_after = |state: &mut PoiseState, lid_closed, set| {
        state.output_mgmt.lid_closed = Some(lid_closed);
        state.output_mgmt.overrides = entry(Some(set));
        state.request_output_reload(false);
        state.process_virtual_output_requests();
        let set = state.output_mgmt.overrides.get("OUT-1");
        set.and_then(|o| o.enabled)
    };
    assert_eq!(set_after(&mut state, true, false), Some(false));
    assert_eq!(set_after(&mut state, false, true), None);
    assert_eq!(set_after(&mut state, false, false), None);

    // The same with a layout from a display program.
    state.output_mgmt.arranged = entry(Some(true));
    assert_eq!(set_after(&mut state, true, false), Some(false));
    assert_eq!(set_after(&mut state, false, false), Some(true));
}

/// A mode that was refused gets another chance at the next plug event. One that the link failed with
/// does not: a bad link sends such an event itself, and the two would go round for ever.
#[test]
fn a_mode_that_the_link_failed_with_stays_out() {
    let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
    state.process_virtual_output_requests();
    let mut head = state.output_mgmt.heads["OUT-1"].clone();
    let mode = |width, height, preferred| poise_types::OutputModeInfo {
        width,
        height,
        refresh_mhz: 60_000,
        preferred,
    };
    let [high, low] = [mode(1920, 1080, true), mode(1280, 720, false)];
    head.modes = vec![high, low];
    state.register_head(head.clone());
    let refused = |state: &PoiseState| state.output_mgmt.heads["OUT-1"].refused.len();

    assert!(state.frame_mode_refused("OUT-1", high, "no bandwidth"));
    state.try_refused_modes_again();
    assert_eq!(refused(&state), 0);

    assert!(state.link_mode_failed("OUT-1", high));
    state.try_refused_modes_again();
    state.register_head(head.clone());
    assert_eq!(refused(&state), 1);
    assert!(!state.link_mode_failed("OUT-1", high), "once for each mode");

    // The kernel took a mode away, or another monitor came.
    head.modes = vec![low];
    state.register_head(head);
    assert_eq!(refused(&state), 0);
    assert!(!state.output_mgmt.heads["OUT-1"].link_failed);
}

/// `hdr try` goes back by itself to what was set before, and only `hdr on` keeps HDR.
#[test]
fn hdr_try_goes_back_unless_it_is_kept() {
    use poise_types::OutputDirective::{self, Hdr, HdrTry, Scale};
    let (_tmp, mut runtime, mut state) = make_test_runtime_and_state();
    state.process_virtual_output_requests();
    let ask = |state: &mut PoiseState, what: OutputDirective| {
        state.request_output_directives("OUT-1", &[what]);
        state.process_virtual_output_requests();
    };
    let hdr = |state: &PoiseState| {
        let set = state.output_mgmt.overrides.get("OUT-1");
        set.and_then(|o| o.hdr)
    };
    let saved = |state: &PoiseState| state.output_mgmt.lasting_overrides()["OUT-1"].hdr;
    // Longer than a try lasts in tests.
    let mut wait = |state: &mut PoiseState| {
        let until = std::time::Instant::now() + Duration::from_millis(150);
        while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
            runtime.event_loop.dispatch(Some(left), state).unwrap();
        }
        state.process_virtual_output_requests();
    };

    for before in [None, Some(false)] {
        if let Some(on) = before {
            ask(&mut state, Hdr(on));
        }
        ask(&mut state, HdrTry);
        ask(&mut state, HdrTry);
        ask(&mut state, Scale(1.5));
        assert_eq!(hdr(&state), Some(true));
        assert_eq!(saved(&state), before, "a live switch does not keep a try");
        wait(&mut state);
        assert_eq!(hdr(&state), before, "nobody kept it");
        assert_eq!(state.output_mgmt.heads["OUT-1"].scale, 1.5);
    }

    ask(&mut state, HdrTry);
    ask(&mut state, Hdr(true));
    assert_eq!(saved(&state), Some(true));
    wait(&mut state);
    assert_eq!(hdr(&state), Some(true), "kept");

    ask(&mut state, HdrTry);
    state.reload_outputs();
    state.process_virtual_output_requests();
    ask(&mut state, Scale(1.5));
    wait(&mut state);
    assert_eq!(
        hdr(&state),
        None,
        "a reload ends the try, and what was before it"
    );
}

#[test]
fn emergency_exit_works_while_input_is_held() {
    use crate::keys::PhysicalKey;
    use crate::keys::emergency::EmergencyChord;
    const CTRL: u32 = 29;
    const ALT: u32 = 56;
    const SHIFT: u32 = 42;
    const ESCAPE: u32 = 1;
    const F2: u32 = 60;
    let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
    let mut chord = EmergencyChord::default();
    state.hold_input();
    let keyboard = poise_types::input::DeviceId::unique();
    let mut key = |state: &mut PoiseState, code: u32, pressed| {
        state.physical_key(&mut chord, keyboard, code, pressed, 0)
    };
    assert_eq!(key(&mut state, CTRL, true), PhysicalKey::Done);
    assert_eq!(key(&mut state, ALT, true), PhysicalKey::Done);
    assert_eq!(key(&mut state, F2, true), PhysicalKey::SwitchVt(2));
    assert_eq!(key(&mut state, F2, false), PhysicalKey::Done);
    assert_eq!(key(&mut state, SHIFT, true), PhysicalKey::Done);
    assert_eq!(key(&mut state, ESCAPE, true), PhysicalKey::EmergencyExit);
}

#[test]
fn idle_runtime_sleeps_with_zero_polling_timeout() {
    let (_tmp, runtime, state) = make_test_runtime_and_state();
    assert_eq!(
        runtime.compute_next_wakeup(&state, None),
        None,
        "idle compositor must pass timeout=None to epoll_wait (zero polling)"
    );
    assert_eq!(
        runtime.compute_next_wakeup(&state, Some(Duration::from_millis(8))),
        Some(Duration::from_millis(8)),
        "active backend deadline must be honored"
    );
}

#[test]
fn cursor_motion_does_not_dirty_scene_damage() {
    let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
    state.sync_scene(0.0);
    state.scene.damage.clear();
    assert!(!state.scene.damage.is_dirty());

    state.forward_pointer_motion(Point::new(320.0, 240.0), 10);
    state.forward_pointer_motion(Point::new(640.0, 360.0), 20);
    assert!(
        !state.scene.damage.is_dirty(),
        "cursor-only pointer motion must not inject full-desktop scene damage"
    );
}

/// A mouse that reports 1000 times a second moves a held window once a frame: the shell hears
/// of the newest place right before the frame, or before the button that lets go.
#[test]
fn motion_of_a_held_window_waits_for_the_frame() {
    const LEFT: u32 = 0x110;
    let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
    let win = WindowId(1);
    shell(&mut state).window = Some((win, Rect::new(100.0, 100.0, 300.0, 200.0)));
    state.sync_scene(0.0);
    let rect = |state: &mut PoiseState| shell(state).window.expect("the window").1;
    let start = rect(&mut state);
    state.forward_pointer_motion(Point::new(200.0, 150.0), 0);
    // The client asks for it, as when its title bar is dragged.
    let event = poise_shell::Event::Request {
        window: win,
        request: poise_shell::Request::Move,
    };
    let _ = state.call_shell(|shell, me, fx| shell.event(me, &event, fx));
    assert!(state.shell_pointer_capture && state.plan.dragging);

    for i in 1..=8_u8 {
        state.forward_pointer_motion(Point::new(200.0 + f32::from(i), 150.0), u32::from(i));
    }
    assert!(state.held_motion_waits());
    assert_eq!(rect(&mut state), start, "nothing moves between frames");
    state.sync_scene(0.0);
    assert!(!state.held_motion_waits());
    let moved = rect(&mut state);
    assert_eq!((moved.x, moved.y), (start.x + 8.0, start.y));
    let frame = state.window_plan(win).expect("planned").frame;
    assert_eq!(frame, moved, "the engine knows the new place too");

    // Let go before the next frame: it stays at the last place, not the last frame's.
    state.forward_pointer_motion(Point::new(250.0, 170.0), 9);
    state.forward_pointer_button(LEFT, false, 10);
    let end = rect(&mut state);
    assert_eq!((end.x, end.y), (start.x + 50.0, start.y + 20.0));
    assert!(!state.held_motion_waits());
}

#[test]
fn a_surface_is_visible_on_the_output_that_shows_it() {
    let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
    let out_a = state.primary_output_id.expect("primary output");
    let out_b = state.add_managed_output(
        "OUT-2",
        1280,
        720,
        60_000,
        (0, 0),
        ["Test", "B", ""],
        (1280, 0),
        1.0,
        poise_types::OutputTransform::Normal,
    );
    // On each output a window, and a third that the shell does not draw.
    let first = Rect::new(320.0, 180.0, 640.0, 360.0);
    let second = Rect::new(1600.0, 180.0, 640.0, 360.0);
    let [sid_a, sid_b, sid_hidden] = [Some(first), Some(second), None].map(|drawn_at| {
        let surface = state.scene.surfaces.create_surface();
        let window = WindowId(surface.0);
        if let Some(rect) = drawn_at {
            let kind = SceneNodeKind::SurfaceInstance {
                surface,
                window: Some(window),
                use_frozen_snapshot: false,
            };
            let root = state.scene.root;
            state.scene.add_node(root, kind, rect);
        }
        state.scene.surfaces.commit_buffer(
            surface,
            Some(BufferHandle {
                id: surface.0,
                width: 640,
                height: 360,
                opaque: true,
                generation: 1,
                turn: poise_types::OutputTransform::Normal,
            }),
            Vec::new(),
        );
        surface
    });
    state.sync_scene(0.0);

    let vis_a = state.visible_surfaces_on_output(out_a);
    let vis_b = state.visible_surfaces_on_output(out_b);

    assert!(vis_a.contains(&sid_a), "OUT-1 must see window A");
    assert!(!vis_a.contains(&sid_b), "OUT-1 must NOT see window B");
    assert!(
        !vis_a.contains(&sid_hidden),
        "OUT-1 must NOT see what is not drawn"
    );

    assert!(vis_b.contains(&sid_b), "OUT-2 must see window B");
    assert!(!vis_b.contains(&sid_a), "OUT-2 must NOT see window A");
    assert!(
        !vis_b.contains(&sid_hidden),
        "OUT-2 must NOT see what is not drawn"
    );
}

#[test]
fn explicit_sync_retains_buffer_until_fence_fd_signals() {
    let (_tmp, mut runtime, mut state) = make_test_runtime_and_state();
    let (server_sock, _client_sock) = UnixStream::pair().expect("socket pair");
    let client = runtime
        .display
        .handle()
        .insert_client(server_sock, Arc::new(PoiseClientState::default()))
        .expect("insert client");

    let (done, mut gpu) = std::io::pipe().expect("a pipe");
    let done = Fence::from(OwnedFd::from(done));

    let wl_buf = client
        .create_resource::<WlBuffer, _, PoiseState>(
            &runtime.display.handle(),
            1,
            SinglePixelBufferUserData {
                r: 0,
                g: 0,
                b: 0,
                a: u32::MAX,
            },
        )
        .expect("create wl_buffer");
    let renderer_buf = RendererBuffer::with_implicit(wl_buf);

    assert_eq!(state.in_flight_gl_releases.load(Ordering::Relaxed), 0);
    state.retain_buffers_until_fence(vec![renderer_buf], Some(&done));
    assert_eq!(state.in_flight_gl_releases.load(Ordering::Relaxed), 1);

    // Dispatch before signaling: buffer MUST remain retained!
    runtime
        .event_loop
        .dispatch(Some(Duration::from_millis(5)), &mut state)
        .expect("dispatch before signal");
    assert_eq!(
        state.in_flight_gl_releases.load(Ordering::Relaxed),
        1,
        "buffer must not be released while GPU finish fence is unsignaled"
    );

    // Signal fence: calloop wakes immediately and drops the retained `RendererBuffer`.
    gpu.write_all(&[1]).expect("the GPU is done");
    runtime
        .event_loop
        .dispatch(Some(Duration::from_millis(50)), &mut state)
        .expect("dispatch after signal");
    assert_eq!(
        state.in_flight_gl_releases.load(Ordering::Relaxed),
        0,
        "buffer must be released immediately once GPU finish fence signals"
    );
}

/// The data of an object of which nothing is asked.
struct Silent;

impl ObjectData<PoiseState> for Silent {
    fn request(
        self: Arc<Self>,
        _: &Handle,
        _: &mut PoiseState,
        _: ClientId,
        _: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData<PoiseState>>> {
        None
    }

    fn destroyed(self: Arc<Self>, _: &Handle, _: &mut PoiseState, _: ClientId, _: ObjectId) {}
}

#[test]
fn forget_surface_purges_surface_maps_and_pending_uploads() {
    let (_tmp, runtime, mut state) = make_test_runtime_and_state();
    let (server_sock, _client_sock) = UnixStream::pair().expect("socket pair");
    let client = runtime
        .display
        .handle()
        .insert_client(server_sock, Arc::new(PoiseClientState::default()))
        .expect("insert client");

    let surface = client
        .create_resource_from_objdata::<WlSurface, PoiseState>(
            &runtime.display.handle(),
            1,
            Arc::new(Silent),
        )
        .expect("create a surface");
    let key = surface.id();
    let sid = state.ensure_surface_id(&surface);
    let buf_id = 999u64;
    state.scene.surfaces.commit_buffer(
        sid,
        Some(BufferHandle {
            id: buf_id,
            width: 32,
            height: 32,
            opaque: false,
            generation: 1,
            turn: poise_types::OutputTransform::Normal,
        }),
        Vec::new(),
    );
    state.surface_latest_buffer.insert(sid, buf_id);
    state
        .pending_shm_uploads
        .push(crate::state::PendingShmUpload::SinglePixel {
            surface_id: sid,
            buffer_id: buf_id,
            opaque: true,
            rgba: [255, 0, 0, 255],
        });
    assert_eq!(state.clients.surfaces.id_of(&key), Some(sid));
    assert!(state.scene.surfaces.get(sid).is_some());
    assert_eq!(state.pending_shm_uploads.len(), 1);

    state.forget_surface(&key);

    assert_eq!(state.clients.surfaces.id_of(&key), None);
    assert_eq!(state.clients.surfaces.object(sid), None);
    assert!(!state.surface_latest_buffer.contains_key(&sid));
    assert!(state.scene.surfaces.get(sid).is_none());
    assert!(state.pending_shm_uploads.is_empty());
}
