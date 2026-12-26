//! A window captured the way Posture's pins do it: found in the Sway tree, looked up by its
//! identifier in `ext_foreign_toplevel_list_v1`, and copied with `ext-image-copy-capture-v1`, also
//! while it is on a hidden workspace, where a pin shows it.

use std::collections::BTreeMap;
use std::time::Duration;

use poise_harness::capture::{CaptureClient, ShmTarget};
use poise_harness::common::flat_config;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_ipc::types::IpcTreeNode;
use wayland_client::protocol::wl_shm::Format;
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1,
    ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
};

const W: u32 = 320;
const H: u32 = 180;
const RED: u32 = 0xFFD0_3020;
const BLUE: u32 = 0xFF20_40D0;
/// Long enough for several frames at 60 Hz.
const A_WHILE: Duration = Duration::from_millis(250);

fn walk(node: &IpcTreeNode, found: &mut BTreeMap<String, String>) {
    if let Some(identifier) = &node.foreign_toplevel_identifier {
        found.insert(identifier.clone(), node.name.clone().unwrap_or_default());
    }
    for child in node.nodes.iter().chain(&node.floating_nodes) {
        walk(child, found);
    }
}

/// Every window of the tree: its identifier and its title.
fn in_tree(comp: &HeadlessCompositor) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    walk(&comp.get_tree(), &mut found);
    found
}

fn identifier(comp: &HeadlessCompositor, title: &str) -> String {
    let all = in_tree(comp);
    let found = all.iter().find(|(_, t)| *t == title);
    found
        .unwrap_or_else(|| panic!("{title}: {all:?}"))
        .0
        .clone()
}

fn open(comp: &HeadlessCompositor, title: &str, argb: u32) -> WaylandTestClient {
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel(title, title);
    app.pump_until(|s| s.configure_count > 0);
    app.commit_solid_shm_buffer(argb);
    app.pump(Duration::from_millis(80));
    app
}

fn is(px: [u8; 4], argb: u32) -> bool {
    let [_, r, g, b] = argb.to_be_bytes();
    let near = |a: u8, b: u8| a.abs_diff(b) < 12;
    near(px[0], r) && near(px[1], g) && near(px[2], b)
}

#[test]
fn the_tree_and_the_list_name_a_window_alike() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let mut early = CaptureClient::connect(&comp.wayland_socket);
    let _red = open(&comp, "red", RED);
    let blue = open(&comp, "blue", BLUE);

    let tree = in_tree(&comp);
    assert_eq!(tree.len(), 2, "{tree:?}");
    for id in tree.keys() {
        assert!(!id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_graphic()));
    }
    let mut late = CaptureClient::connect(&comp.wayland_socket);
    assert_eq!(
        early.listed(),
        tree,
        "a list bound before the windows opened"
    );
    assert_eq!(late.listed(), tree, "a list bound after");

    let session = late.ext_window_session(&identifier(&comp, "blue"));
    let (picture, _) = late
        .capture_ext(&session, Format::Argb8888)
        .expect("picture");
    assert!(
        is(picture.pixel(80, 90), BLUE),
        "{:?}",
        picture.pixel(80, 90)
    );

    // The window goes: its capture stops, and its identifier with it.
    let gone = identifier(&comp, "blue");
    drop(blue);
    assert!(late.wait_until(|e| e.session_stopped), "still captured");
    assert!(!late.listed().contains_key(&gone));
    let _blue = open(&comp, "blue", BLUE);
    assert_ne!(identifier(&comp, "blue"), gone);
    assert_eq!(late.listed(), in_tree(&comp));
}

#[test]
fn a_window_on_a_hidden_workspace_stays_live() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let mut app = open(&comp, "pinned", RED);
    comp.run_command("workspace 2");
    app.pump(A_WHILE);

    // Out of sight and not captured: it is not asked to draw.
    let frames = app.state.frames_done;
    app.request_frame();
    assert_eq!(app.frames_after(A_WHILE), frames, "drew for nobody");

    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let session = cap.ext_window_session(&identifier(&comp, "pinned"));
    let (first, _) = cap.capture_ext(&session, Format::Argb8888).expect("first");
    assert!(is(first.pixel(160, 90), RED));

    // Waiting for the next picture lets the app draw, and what it draws is that picture.
    let (frame, target) = cap.ask_ext(&session);
    assert_eq!(app.wait_for_frames(frames + 1), frames + 1);
    assert!(!cap.state.events.ready, "nothing new was drawn yet");
    app.commit_solid_shm_buffer(BLUE);
    assert!(cap.wait_until(|e| e.ready || e.failed));
    assert!(is(target.read_frame().pixel(160, 90), BLUE));
    frame.destroy();

    // Nobody waits any more: it rests again.
    app.request_frame();
    assert_eq!(app.frames_after(A_WHILE), frames + 1);
}

/// A pin stands on a screen, may cover the very window it shows, and is redrawn for every
/// picture: counting that as a change of the window would never end.
#[test]
fn only_the_window_itself_makes_a_new_picture() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let mut app = open(&comp, "still", RED);
    let mut over = open(&comp, "over", BLUE);
    comp.run_command("[title=over] floating enable, move position 0 0");
    app.wait_for_size((W as i32, H as i32));
    app.commit_solid_shm_buffer(RED);
    app.pump(A_WHILE);

    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let session = cap.ext_window_session(&identifier(&comp, "still"));
    let (first, _) = cap.capture_ext(&session, Format::Argb8888).expect("first");
    for (x, y) in [(2, 2), (100, 90), (W - 3, H - 3)] {
        assert!(is(first.pixel(x, y), RED), "covered at {x},{y}");
    }
    let (frame, target) = cap.ask_ext(&session);
    for argb in [RED, BLUE, RED] {
        over.commit_solid_shm_buffer(argb);
        assert!(!cap.holds_within(Duration::from_millis(80), |e| e.ready || e.failed));
    }
    app.commit_solid_shm_buffer(BLUE);
    assert!(cap.wait_until(|e| e.ready || e.failed));
    assert!(is(target.read_frame().pixel(2, 2), BLUE));
    frame.destroy();
}

#[test]
fn a_resized_window_gets_a_buffer_of_its_new_size() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let mut app = open(&comp, "one", RED);
    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let session = cap.ext_window_session(&identifier(&comp, "one"));
    assert_eq!(cap.state.events.session_size, Some((W, H)));
    cap.capture_ext(&session, Format::Argb8888).expect("first");
    let (frame, _target) = cap.ask_ext(&session);
    let _two = open(&comp, "two", BLUE);
    app.wait_for_size((W as i32 / 2, H as i32));
    app.commit_solid_shm_buffer(BLUE);
    let ok = cap.wait_until(|e| e.failed && e.session_done);
    assert!(ok, "{:?}", cap.state.events);
    assert_eq!(cap.state.events.session_size, Some((W / 2, H)));
    frame.destroy();
    let (picture, _) = cap.capture_ext(&session, Format::Argb8888).expect("again");
    assert!(is(picture.pixel(W / 2 - 2, H - 2), BLUE));
}

/// A window whose client draws a shadow around it and a video in a subsurface.
#[test]
fn the_picture_is_the_whole_window_and_only_that() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let mut app = open(&comp, "framed", RED);
    let (surface, xdg) = (
        app.state.surface.clone().expect("surface"),
        app.state.xdg_surface.clone().expect("xdg_surface"),
    );
    app.commit_framed_buffer(&surface, &xdg, (W as i32, H as i32), 10, 2, RED);
    app.attach_child_subsurface(10 + 50, 10 + 40, 60, 30);
    app.pump(Duration::from_millis(80));

    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let session = cap.ext_window_session(&identifier(&comp, "framed"));
    assert_eq!(cap.state.events.session_size, Some((W * 2, H * 2)));
    let (picture, _) = cap
        .capture_ext(&session, Format::Argb8888)
        .expect("picture");
    for (x, y) in [(1, 1), (W * 2 - 2, H * 2 - 2), (96, 90), (224, 150)] {
        assert!(
            is(picture.pixel(x, y), RED),
            "{x},{y}: {:?}",
            picture.pixel(x, y)
        );
    }
    for (x, y) in [(104, 84), (216, 136)] {
        assert!(is(picture.pixel(x, y), 0xFFFF_FFFF), "no video at {x},{y}");
    }
}

#[test]
fn a_lock_gives_out_no_window() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let mut app = open(&comp, "secret", RED);
    let id = identifier(&comp, "secret");
    let mut pin = CaptureClient::connect(&comp.wayland_socket);
    let pinned = pin.ext_window_session(&id);
    pin.capture_ext(&pinned, Format::Argb8888)
        .expect("unlocked");
    let (frame, target) = pin.ask_ext(&pinned);

    let mut locker = WaylandTestClient::connect(&comp.wayland_socket);
    let qh = locker.queue.handle();
    let manager = locker.state.session_lock_mgr.clone().expect("lock manager");
    let lock = manager.lock(&qh, ());
    let surface = (locker.state.compositor.as_ref().expect("compositor")).create_surface(&qh, ());
    let output = locker.state.output.clone().expect("output");
    locker.state.lock_surface = Some(lock.get_lock_surface(&surface, &output, &qh, ()));
    locker.state.surface = Some(surface);
    locker.state.session_lock = Some(lock.clone());
    locker.pump(Duration::from_millis(120));
    let (serial, _, _) = locker
        .state
        .pending_lock_configure
        .take()
        .expect("configure");
    locker
        .state
        .lock_surface
        .as_ref()
        .expect("surface")
        .ack_configure(serial);
    locker.commit_solid_shm_buffer(0xFFF0_F0F0);
    locker.pump(Duration::from_millis(80));
    assert!(locker.state.session_locked_event);

    // The one waiting hears nothing of what the window draws now, and the app may rest.
    let frames = app.state.frames_done;
    app.request_frame();
    app.commit_solid_shm_buffer(BLUE);
    assert!(!pin.holds_within(A_WHILE, |e| e.ready || e.failed));
    assert_eq!(app.frames_after(A_WHILE), frames);
    assert!(target.read_frame().data.iter().all(|&b| b == 0));

    // A new one gets black, once.
    let mut late = CaptureClient::connect(&comp.wayland_socket);
    let new = late.ext_window_session(&id);
    let (black, _) = late.capture_ext(&new, Format::Argb8888).expect("black");
    assert!(black.data.chunks_exact(4).all(|p| p[..3] == [0, 0, 0]));
    let (_late_frame, late_target) = late.ask_ext(&new);
    assert!(!late.holds_within(A_WHILE, |e| e.ready || e.failed));

    // Unlocked, both get what the window shows.
    lock.unlock_and_destroy();
    locker.pump(Duration::from_millis(50));
    for (cap, target) in [(&mut pin, &target), (&mut late, &late_target)] {
        assert!(cap.wait_until(|e| e.ready || e.failed));
        assert!(is(target.read_frame().pixel(100, 90), BLUE));
    }
    frame.destroy();
}

/// A client that takes a new picture of a window every `every` frames of the screen, or as soon
/// after as there is one.
struct Camera {
    client: CaptureClient,
    session: ExtImageCopyCaptureSessionV1,
    every: usize,
    asked_at: usize,
    waiting: Option<(ExtImageCopyCaptureFrameV1, ShmTarget)>,
    /// The frame of the screen in which each picture came.
    pictures: Vec<usize>,
}

impl Camera {
    fn new(comp: &HeadlessCompositor, title: &str, every: usize) -> Self {
        let mut client = CaptureClient::connect(&comp.wayland_socket);
        let session = client.ext_window_session(&identifier(comp, title));
        Self {
            client,
            session,
            every,
            asked_at: 0,
            waiting: None,
            pictures: Vec::new(),
        }
    }

    fn step(&mut self, now: usize) {
        let _ = self.client.queue.roundtrip(&mut self.client.state);
        if self.client.state.events.ready
            && let Some((frame, _target)) = self.waiting.take()
        {
            frame.destroy();
            self.pictures.push(now);
        }
        assert!(!self.client.state.events.failed, "no picture");
        if self.waiting.is_none() && now >= self.asked_at + self.every {
            self.asked_at = now;
            self.waiting = Some(self.client.ask_ext(&self.session));
        }
    }

    /// The pictures came one in `every` frames of the `frames` that passed, evenly.
    fn assert_pace(&self, every: usize, frames: usize) {
        let (got, due) = (self.pictures.len(), frames / every);
        assert!(
            got.abs_diff(due) <= 3,
            "{got} pictures in {frames} frames, not {due}: {:?}",
            self.pictures
        );
        // A picture may be heard of in the frame before or after its own.
        let mut gaps = self.pictures.windows(2).map(|p| p[1] - p[0]);
        assert!(
            gaps.all(|gap| gap.abs_diff(every) <= 1),
            "{:?}",
            self.pictures
        );
    }
}

/// A video on a hidden workspace, and a window in sight whose frame callbacks count the frames of
/// the screen. The clock stands still, so a slow machine does not end a film.
struct Film {
    comp: HeadlessCompositor,
    video: WaylandTestClient,
    screen: WaylandTestClient,
    drawn: usize,
    may_draw: bool,
    answered: usize,
}

const FRAMES: usize = 90;

impl Film {
    fn new() -> Self {
        let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
        let video = open(&comp, "video", RED);
        comp.run_command("workspace 2");
        let mut screen = open(&comp, "screen", BLUE);
        screen.pump(A_WHILE);
        Self {
            comp,
            video,
            screen,
            drawn: 0,
            may_draw: true,
            answered: 0,
        }
    }

    /// Play for `FRAMES` frames of the screen: a new picture on a frame callback, at most every
    /// `every` frames. Gives how many frames passed.
    ///
    /// In each frame the video draws, then the cameras ask, then the screen asks for the next one,
    /// and each has been heard before the next acts. So the counts do not depend on how fast the
    /// machine is.
    fn play(&mut self, every: usize, cameras: &mut [Camera]) -> usize {
        let start = self.screen.state.frames_done;
        let mut drew_at = None;
        for now in start..start + FRAMES {
            let _ = self.video.queue.roundtrip(&mut self.video.state);
            if self.video.state.frames_done > self.answered {
                self.answered = self.video.state.frames_done;
                self.may_draw = true;
            }
            if self.may_draw && drew_at.is_none_or(|at| now >= at + every) {
                self.may_draw = false;
                drew_at = Some(now);
                self.drawn += 1;
                self.video
                    .draw(if self.drawn % 2 == 0 { RED } else { BLUE });
            }
            for camera in &mut *cameras {
                camera.step(now);
            }
            self.screen.request_frame();
            assert_eq!(self.screen.wait_for_frames(now + 1), now + 1);
        }
        FRAMES
    }
}

/// What a pinned video looks like: before, each picture was drawn only after it was asked for, and
/// a video at 60 was seen at 30 or less.
#[test]
fn a_hidden_video_is_filmed_at_full_speed() {
    let mut film = Film::new();
    let mut cameras = [Camera::new(&film.comp, "video", 1)];
    let frames = film.play(1, &mut cameras);
    cameras[0].assert_pace(1, frames);
}

#[test]
fn a_hidden_video_at_half_speed_is_filmed_at_half_speed() {
    let mut film = Film::new();
    let mut cameras = [Camera::new(&film.comp, "video", 1)];
    let frames = film.play(2, &mut cameras);
    cameras[0].assert_pace(2, frames);
}

#[test]
fn a_hidden_window_draws_no_more_than_is_filmed() {
    let mut film = Film::new();
    let mut cameras = [Camera::new(&film.comp, "video", 2)];
    let frames = film.play(1, &mut cameras);
    cameras[0].assert_pace(2, frames);
    let seen = cameras[0].pictures.len();
    assert!(film.drawn <= seen + 3, "drew {} for {seen}", film.drawn);
}

#[test]
fn two_films_of_one_window_do_not_slow_each_other() {
    let mut film = Film::new();
    let mut cameras = [1, 1, 2].map(|every| Camera::new(&film.comp, "video", every));
    let frames = film.play(1, &mut cameras);
    for (camera, every) in cameras.iter().zip([1, 1, 2]) {
        camera.assert_pace(every, frames);
    }
}

#[test]
fn a_window_rests_when_its_film_ends() {
    let mut film = Film::new();
    let mut cameras = [1, 1].map(|every| Camera::new(&film.comp, "video", every));
    film.play(1, &mut cameras);

    // One of the two ends: the other goes on at its pace.
    let [mut stays, ends] = cameras;
    ends.session.destroy();
    drop(ends);
    stays.pictures.clear();
    let mut cameras = [stays];
    let frames = film.play(1, &mut cameras);
    cameras[0].assert_pace(1, frames);

    // Both ended: at most the picture that was on its way, then no more.
    drop(cameras);
    let before = film.drawn;
    film.play(1, &mut []);
    assert!(film.drawn <= before + 2, "drew {}", film.drawn - before);
}

/// A picture now and then, as a list of windows takes them, does not let the window draw ahead:
/// the next picture would show that old state.
#[test]
fn single_pictures_do_not_make_a_hidden_window_draw_ahead() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), false);
    let mut app = open(&comp, "still", RED);
    comp.run_command("workspace 2");
    app.pump(A_WHILE);
    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let session = cap.ext_window_session(&identifier(&comp, "still"));
    let frames = app.state.frames_done;
    for argb in [BLUE, RED, BLUE] {
        app.draw(argb);
        let (picture, _) = cap.capture_ext(&session, Format::Argb8888).expect("one");
        assert!(is(picture.pixel(160, 90), argb));
        assert_eq!(app.frames_after(A_WHILE), frames, "drew ahead");
    }
}
