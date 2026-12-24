//! Tier 3: an app is told its final size and scale the moment a change starts, and can draw then.
//!
//! The apps run in threads of their own and log when they were told what, so what the compositor
//! does between a change and the bytes (a frame it draws, say) shows.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use poise_harness::{HeadlessCompositor, Told, WaylandTestClient};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

/// An app in a thread of its own. It draws a size it is told only after its last frame callback was
/// answered, as Chrome and GTK do.
struct App {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<WaylandTestClient>,
}

impl App {
    fn run(mut client: WaylandTestClient) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut scales = client.state.preferred_scales.len();
            while !stopped.load(Ordering::Relaxed) {
                client.read_events(Duration::from_millis(5));
                let rescaled = client.state.preferred_scales.len() > scales;
                let may = client.state.frames_done >= drawn(&client);
                if may && (rescaled || client.state.pending_configure_serial.is_some()) {
                    scales = client.state.preferred_scales.len();
                    client.draw(0xFF20_40D0);
                }
            }
            client
        });
        Self { stop, thread }
    }

    fn finish(self) -> WaylandTestClient {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.join().expect("the app's thread")
    }
}

/// How often `client` drew, each time with a frame callback.
fn drawn(client: &WaylandTestClient) -> usize {
    let drew = |(_, what): &&(Instant, Told)| matches!(what, Told::Drew(..));
    client.state.log.iter().filter(drew).count()
}

const PANEL: (u32, u32) = (2560, 1440);

/// Two screens, 2560 x 1440 at scale 2 and 1.25, drawn with GLES on the GPU at 60 Hz.
fn desk() -> HeadlessCompositor {
    let comp = HeadlessCompositor::start_drawing_on_the_gpu_with(PANEL.0, PANEL.1, |c| {
        c.appearance.animate_layout = true;
    });
    set_up(&comp);
    comp
}

fn set_up(comp: &HeadlessCompositor) {
    run(comp, "poise_add_virtual_output DP-1 2560 1440");
    run(comp, "output HEADLESS-1 scale 2 pos 0 0");
    run(comp, "output DP-1 scale 1.25 pos 1280 0");
    poise_harness::wait::wait_for("the scales", || {
        let s: Vec<f32> = comp.get_outputs().iter().map(|o| o.scale).collect();
        s.contains(&2.0) && s.contains(&1.25)
    });
    run(comp, "focus output HEADLESS-1");
}

fn run(comp: &HeadlessCompositor, command: &str) {
    let reply = comp.run_command(command);
    assert!(!reply.contains("\"success\":false"), "{command}: {reply}");
}

fn open(comp: &HeadlessCompositor, name: &str) -> WaylandTestClient {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel(name, name);
    client.bind_fractional_scale();
    client.pump(Duration::from_millis(60));
    client
}

/// Two screens at scale 2 and 1.25, drawn on nothing, without animations.
fn plain_desk() -> HeadlessCompositor {
    let comp = HeadlessCompositor::start(PANEL.0, PANEL.1);
    set_up(&comp);
    comp
}

/// Everything the compositor sent `client` so far; no request goes to the compositor.
fn arrived(client: &mut WaylandTestClient) -> Vec<Told> {
    let from = client.state.log.len();
    while client.read_events(Duration::ZERO) {}
    since(client, from)
}

fn since(client: &WaylandTestClient, from: usize) -> Vec<Told> {
    let log = &client.state.log[from..];
    log.iter().map(|(_, what)| what.clone()).collect()
}

/// What `client` was told from `command` until it was told something like `last`. It only listens.
fn told_until(
    comp: &HeadlessCompositor,
    client: &mut WaylandTestClient,
    command: &str,
    last: fn(&Told) -> bool,
) -> Vec<Told> {
    arrived(client);
    let from = client.state.log.len();
    run(comp, command);
    let start = Instant::now();
    while !since(client, from).iter().any(last) && start.elapsed() < poise_harness::wait::guard() {
        client.read_events(Duration::from_millis(20));
    }
    since(client, from)
}

/// The scale of the new output comes ahead of the size there.
#[test]
fn a_move_to_another_output_tells_the_scale_first() {
    let comp = plain_desk();
    let mut b = open(&comp, "b");
    let is_size = |t: &Told| matches!(t, Told::Size(..));
    let told = told_until(&comp, &mut b, "move container to output DP-1", is_size);
    let scale = told.iter().position(|t| *t == Told::Scale(150));
    let size = told.iter().position(|t| matches!(t, Told::Size(..)));
    assert!(
        scale.is_some() && size.is_some() && scale < size,
        "{told:?}"
    );
}

/// Chrome and GTK draw when their last frame callback is answered. One that waits for that out of
/// sight gets it with its new size, so that its picture is right before it shows. It gets no
/// other: out of sight it has no clock.
#[test]
fn a_hidden_app_may_draw_its_new_size_once() {
    let comp = plain_desk();
    let mut a = open(&comp, "a");
    let mut h = open(&comp, "h");
    run(&comp, "workspace 5");
    h.pump(Duration::from_millis(60));
    a.pump(Duration::from_millis(60));
    h.draw(0xFF20_40D0);
    assert_eq!(
        h.frames_after(Duration::from_millis(100)),
        0,
        "out of sight"
    );

    let command = "[app_id=a] move container to workspace 6";
    let told = told_until(&comp, &mut h, command, |t| *t == Told::Frame);
    let size = told.iter().position(|t| matches!(t, Told::Size(..)));
    let frame = told.iter().position(|t| *t == Told::Frame);
    assert!(
        size.is_some() && size < frame,
        "size, then callback: {told:?}"
    );

    h.draw(0xFF20_40D0);
    assert_eq!(h.frames_after(Duration::from_millis(200)), 1, "no clock");
}

/// An app that comes into sight has its frame callback answered.
#[test]
fn an_app_that_comes_into_sight_may_draw_at_once() {
    let comp = plain_desk();
    let mut h = open(&comp, "h");
    run(&comp, "workspace 5");
    h.pump(Duration::from_millis(60));
    h.draw(0xFF20_40D0);
    assert_eq!(
        h.frames_after(Duration::from_millis(100)),
        0,
        "out of sight"
    );
    let told = told_until(&comp, &mut h, "workspace 1", |t| *t == Told::Frame);
    assert!(told.contains(&Told::Frame), "{told:?}");
}

/// The scale of a screen changes: a panel and the lock screen are told the scale, then their size.
#[test]
fn panels_and_the_lock_screen_are_told_the_scale_then_the_size() {
    let comp = plain_desk();
    let mut panel = WaylandTestClient::connect(&comp.wayland_socket);
    panel.open_layer_surface_anchored("bar", Anchor::Top | Anchor::Left | Anchor::Right, 0, 40, 40);
    panel.bind_fractional_scale();

    let mut lock = WaylandTestClient::connect(&comp.wayland_socket);
    let qh = lock.queue.handle();
    let state = &mut lock.state;
    let session = state.session_lock_mgr.as_ref().unwrap().lock(&qh, ());
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let output = state.output.as_ref().unwrap();
    state.lock_surface = Some(session.get_lock_surface(&surface, output, &qh, ()));
    state.session_lock = Some(session);
    state.surface = Some(surface);
    lock.bind_fractional_scale();
    assert_eq!(lock.state.preferred_scale_120, Some(240));
    let (serial, ..) = lock.state.pending_lock_configure.take().unwrap();
    lock.state
        .lock_surface
        .as_ref()
        .unwrap()
        .ack_configure(serial);
    lock.commit_solid_shm_buffer(0xFF10_1014);

    arrived(&mut panel);
    arrived(&mut lock);
    run(&comp, "output HEADLESS-1 scale 1.6");
    let full = Told::Size(1600, 900);
    for (name, app, size) in [
        ("panel", &mut panel, Told::Size(1600, 40)),
        ("lock", &mut lock, full),
    ] {
        let from = app.state.log.len();
        let all_there =
            |s: &poise_harness::ClientState| s.log[from..].iter().any(|(_, t)| *t == size);
        app.pump_until(all_there);
        let told: Vec<_> = app.state.log[from..]
            .iter()
            .map(|(_, t)| t.clone())
            .collect();
        let at = |what: &Told| told.iter().position(|t| t == what);
        let (scale, at_size) = (at(&Told::Scale(192)), at(&size));
        assert!(scale.is_some() && scale < at_size, "{name}: {told:?}");
    }
}

/// An app that draws on every callback stays at the pace of the screen (60 Hz) while its size
/// changes far more often than that.
#[test]
fn many_new_sizes_do_not_make_an_app_faster_than_the_screen() {
    // Drawn on nothing, a frame follows each change at once; this desk has the pace of a screen.
    let comp = desk();
    let _a = open(&comp, "a");
    let b = open(&comp, "b");
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let thread = std::thread::spawn(move || {
        let mut b = b;
        b.draw(0xFF20_40D0);
        while !stopped.load(Ordering::Relaxed) {
            b.read_events(Duration::from_millis(2));
            if b.state.frames_done >= drawn(&b) {
                b.draw(0xFF20_40D0);
            }
        }
        b
    });
    let start = Instant::now();
    let mut sizes = 0;
    while start.elapsed() < Duration::from_millis(1000) {
        let way = if sizes % 2 == 0 { "shrink" } else { "grow" };
        run(&comp, &format!("resize {way} width 10 px"));
        sizes += 1;
        std::thread::sleep(Duration::from_millis(3));
    }
    let frames = start.elapsed().as_secs_f64() * 60.0;
    stop.store(true, Ordering::Relaxed);
    let b = thread.join().expect("the app's thread");
    let drew = drawn(&b) as f64;
    assert!(
        drew <= frames * 1.15 + 3.0,
        "{drew} times in {frames:.0} frames, over {sizes} sizes"
    );
}

/// A window that rests at another scale is drawn by its app at that scale; the overview, which
/// passes, tells nobody.
#[test]
fn a_window_shown_scaled_is_told_the_scale_it_rests_at() {
    let comp = plain_desk();
    let mut b = unmapped(&comp, "b");
    b.commit_solid_shm_buffer(0xFF20_40D0);
    b.pump(Duration::from_millis(60));
    b.state.preferred_scales.clear();
    let told = |b: &mut WaylandTestClient, command: &str| {
        run(&comp, command);
        b.pump(Duration::from_millis(100));
        let scales: Vec<u32> = b.state.preferred_scales.iter().map(|(_, s)| *s).collect();
        b.state.preferred_scales.clear();
        scales
    };
    assert_eq!(told(&mut b, "poise_window_scale 0.5"), [120]);
    assert!(told(&mut b, "poise_overview").is_empty());
    assert!(told(&mut b, "poise_overview").is_empty());
    assert_eq!(
        told(&mut b, "poise_window_scale 4"),
        [480],
        "no more than twice"
    );
    assert_eq!(told(&mut b, "poise_window_scale reset"), [240]);
}

/// A window that a rule opens on another output knows that output's scale before its first buffer.
#[test]
fn a_new_window_knows_its_scale_before_it_draws() {
    let comp = plain_desk();
    run(&comp, "for_window [app_id=n] move container to output DP-1");
    let mut n = unmapped(&comp, "n");
    let scale = |c: &WaylandTestClient| c.state.preferred_scale_120;
    assert_eq!(scale(&n), Some(150), "with its first configure");
    // Another commit before the buffer keeps it.
    n.commit_surface();
    n.commit_surface();
    assert_eq!(scale(&n), Some(150));
    n.commit_solid_shm_buffer(0xFF20_40D0);
    n.pump(Duration::from_millis(60));
    let scales = &n.state.preferred_scales;
    assert_eq!(scale(&n), Some(150), "{scales:?}");
    assert!(
        scales.len() <= 2,
        "at most the guess and the place: {scales:?}"
    );
}

/// The focus goes to another output before the first buffer: the window opens there, and is told.
#[test]
fn a_new_window_that_lands_elsewhere_is_told() {
    let comp = plain_desk();
    let mut n = unmapped(&comp, "n");
    assert_eq!(n.state.preferred_scale_120, Some(240));
    run(&comp, "focus output DP-1");
    n.commit_solid_shm_buffer(0xFF20_40D0);
    n.pump(Duration::from_millis(60));
    assert_eq!(n.state.preferred_scale_120, Some(150));
}

/// Nothing is sent while nothing changes, also to an app that never answered its last configure.
#[test]
fn an_idle_app_is_told_nothing() {
    let comp = plain_desk();
    let mut a = open(&comp, "a");
    let mut b = open(&comp, "b");
    a.pump(Duration::from_millis(60));
    run(&comp, "resize shrink width 100 px");
    std::thread::sleep(Duration::from_millis(300));
    arrived(&mut a);
    arrived(&mut b);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(arrived(&mut a), []);
    assert_eq!(arrived(&mut b), []);
}

/// A toplevel with its first configure and no buffer yet, told scales from the start.
fn unmapped(comp: &HeadlessCompositor, name: &str) -> WaylandTestClient {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    let qh = client.queue.handle();
    let state = &mut client.state;
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let xdg = state
        .wm_base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_app_id(name.to_string());
    let scales = state.fractional_scale_mgr.as_ref().unwrap();
    state.fractional_scale = Some(scales.get_fractional_scale(&surface, &qh, ()));
    surface.commit();
    state.surface = Some(surface);
    state.xdg_surface = Some(xdg);
    state.toplevel = Some(toplevel);
    client.wait_for_configure();
    client
}

/// A case of [`measure`]: what happens before, and the change itself.
struct Case {
    name: &'static str,
    before: &'static str,
    change: &'static str,
}

/// When the app was told its last size and scale, began to draw them, and had them on screen, in
/// ms from the change; how many sizes it was told, and the scale it ended with.
struct Times {
    told: Option<f64>,
    begins: Option<f64>,
    on_screen: Option<f64>,
    sizes: usize,
    scale: u32,
}

fn time(case: &Case) -> Times {
    let comp = desk();
    let _a = open(&comp, "a");
    let mut b = open(&comp, "b");
    let mut c = (case.name == "close").then(|| open(&comp, "c"));
    b.pump(Duration::from_millis(500));
    if !case.before.is_empty() {
        run(&comp, case.before);
        b.pump(Duration::from_millis(500));
        // Its last picture waits for its callback, as in an app that was drawing when it went
        // out of sight.
        b.draw(0xFF20_40D0);
    }
    if case.name == "open" {
        c = Some(unmapped(&comp, "c"));
    }
    let app = App::run(b);
    std::thread::sleep(Duration::from_millis(100));
    let t0 = Instant::now();
    match case.name {
        "open" => c.as_mut().unwrap().commit_solid_shm_buffer(0xFF20_40D0),
        "close" => drop(c.take()),
        _ => run(&comp, case.change),
    }
    std::thread::sleep(Duration::from_millis(600));
    let b = app.finish();
    let log: Vec<(f64, &Told)> = b
        .state
        .log
        .iter()
        .filter(|(at, _)| *at >= t0)
        .map(|(at, what)| ((*at - t0).as_secs_f64() * 1e3, what))
        .collect();
    let is_news = |what: &Told| matches!(what, Told::Size(..) | Told::Scale(_));
    let told = log.iter().rposition(|(_, what)| is_news(what));
    let after = |from: Option<usize>, is: fn(&Told) -> bool| {
        let from = from?;
        Some(from + log[from..].iter().position(|(_, what)| is(what))?)
    };
    let begins = after(told, |what| matches!(what, Told::Drew(..)));
    let on_screen = after(begins, |what| *what == Told::Frame);
    let at = |i: Option<usize>| i.map(|i| log[i].0);
    Times {
        told: at(told),
        begins: at(begins),
        on_screen: at(on_screen),
        sizes: log
            .iter()
            .filter(|(_, what)| matches!(what, Told::Size(..)))
            .count(),
        scale: b.state.preferred_scale_120.unwrap_or(0),
    }
}

/// Prints when an app is told and draws in each case: `-- --ignored --nocapture`, with
/// `TMPDIR=/dev/shm`, so that the apps' buffers do not wait for the disk.
#[test]
#[ignore = "a measurement, to read"]
fn measure() {
    let median = |mut all: Vec<f64>| {
        all.sort_by(f64::total_cmp);
        let middle = all.get(all.len() / 2);
        middle.map_or("never".to_string(), |m| {
            format!("{m:.1} ({} runs)", all.len())
        })
    };
    println!("case | told | begins to draw | on screen (ms, median) | sizes told | scale");
    for (name, before, change) in [
        ("open", "", ""),
        ("close", "", ""),
        ("resize", "", "resize shrink width 100 px"),
        ("fullscreen", "", "fullscreen enable"),
        ("to other output", "", "move container to output DP-1"),
        ("to other workspace", "", "move container to workspace 6"),
        ("window scale", "", "poise_window_scale 0.5"),
        (
            "hidden workspace, new size",
            "workspace 5",
            "[app_id=a] move container to workspace 6",
        ),
        (
            "inactive tab, new size",
            "layout tabbed; focus left",
            "layout splith",
        ),
    ] {
        let case = Case {
            name,
            before,
            change,
        };
        let runs: Vec<Times> = (0..5).map(|_| time(&case)).collect();
        println!(
            "{name} | {} | {} | {} | {} | {}",
            median(runs.iter().filter_map(|r| r.told).collect()),
            median(runs.iter().filter_map(|r| r.begins).collect()),
            median(runs.iter().filter_map(|r| r.on_screen).collect()),
            runs.iter().map(|r| r.sizes).max().unwrap_or(0),
            runs[0].scale
        );
    }
}
