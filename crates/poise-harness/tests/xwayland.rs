//! Tier 3: real X11 clients through xwayland-satellite + Xwayland on a headless Poise.
//!
//! Needs `xwayland-satellite` (on `PATH` or `$POISE_XWAYLAND_SATELLITE`) and `Xwayland` on
//! `PATH`. Without them the test prints why and passes, unless `POISE_REQUIRE_XWAYLAND=1`
//! (set on GitHub and in `dev/gate.sh`), where a missing binary fails it.

use std::sync::mpsc;
use std::time::Duration;

use poise_backend::xwayland::find_satellite;
use poise_config::{PoiseConfig, XwaylandMode};
use poise_harness::capture::CaptureClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient, wait};
use poise_ipc::IpcTreeNode;
use poise_wm::WindowRule;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux,
    ConnectionExt as _, CreateWindowAux, EventMask, GrabMode, GrabStatus, PropMode, Window,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

const UTILITY: &str = "_NET_WM_WINDOW_TYPE_UTILITY";

pub(crate) fn xwayland_available() -> bool {
    let have_xwayland = std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("Xwayland").is_file()));
    let have_satellite = find_satellite().is_some();
    if have_xwayland && have_satellite {
        return true;
    }
    let msg = format!(
        "skipping: Xwayland on PATH = {have_xwayland}, xwayland-satellite found = {have_satellite}"
    );
    assert!(
        std::env::var_os("POISE_REQUIRE_XWAYLAND").is_none(),
        "POISE_REQUIRE_XWAYLAND is set but {msg}"
    );
    eprintln!("{msg}");
    false
}

pub(crate) fn all_windows(node: &IpcTreeNode, floating: bool, out: &mut Vec<(IpcTreeNode, bool)>) {
    if node.window_id.is_some() {
        out.push((node.clone(), floating));
    }
    for child in &node.nodes {
        all_windows(child, floating, out);
    }
    for child in &node.floating_nodes {
        all_windows(child, true, out);
    }
}

fn x11_window(comp: &HeadlessCompositor, class: &str) -> Option<(IpcTreeNode, bool)> {
    let mut out = Vec::new();
    all_windows(&comp.get_tree(), false, &mut out);
    out.into_iter().find(|(n, _)| {
        n.shell.as_deref() == Some("xwayland")
            && n.window_properties
                .as_ref()
                .is_some_and(|p| p.class == class)
    })
}

/// `timeout` of run time scaled by `POISE_TEST_TIMEOUT_SCALE`, and never less than the harness's
/// hang guard: Xwayland and the satellite start slowly on a loaded machine.
fn patience(timeout: Duration) -> wait::Patience {
    wait::Patience::with_budget(wait::guard().max(timeout.mul_f64(wait::scale())))
}

fn wait_for<T>(what: &str, timeout: Duration, mut f: impl FnMut() -> Option<T>) -> T {
    let mut patience = patience(timeout);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(!patience.exhausted(), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub(crate) struct X11Client {
    pub(crate) conn: RustConnection,
    screen: usize,
}

impl X11Client {
    /// Connect on a thread so a broken server cannot hang the test forever.
    pub(crate) fn connect(display: &str) -> Self {
        let (tx, rx) = mpsc::channel();
        let target = display.to_string();
        std::thread::spawn(move || {
            let _ = tx.send(RustConnection::connect(Some(&target)).map_err(|e| e.to_string()));
        });
        let (conn, screen) = wait::try_recv(&rx)
            .unwrap_or_else(|| panic!("X11 connection to {display} timed out"))
            .expect("X11 connect");
        Self { conn, screen }
    }

    pub(crate) fn root(&self) -> Window {
        self.conn.setup().roots[self.screen].root
    }

    pub(crate) fn atom(&self, name: &str) -> u32 {
        self.conn
            .intern_atom(false, name.as_bytes())
            .unwrap()
            .reply()
            .unwrap()
            .atom
    }

    pub(crate) fn open(
        &self,
        title: &str,
        class: &str,
        transient_for: Option<Window>,
        window_type: Option<&str>,
    ) -> Window {
        let screen = &self.conn.setup().roots[self.screen];
        let win = self.conn.generate_id().unwrap();
        self.conn
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                win,
                screen.root,
                0,
                0,
                300,
                200,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new()
                    .background_pixel(screen.white_pixel)
                    .event_mask(EventMask::FOCUS_CHANGE | EventMask::STRUCTURE_NOTIFY),
            )
            .unwrap();
        self.conn
            .change_property8(
                PropMode::REPLACE,
                win,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                title.as_bytes(),
            )
            .unwrap();
        let wm_class = format!("{}\0{class}\0", class.to_lowercase());
        self.conn
            .change_property8(
                PropMode::REPLACE,
                win,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                wm_class.as_bytes(),
            )
            .unwrap();
        if let Some(parent) = transient_for {
            self.conn
                .change_property32(
                    PropMode::REPLACE,
                    win,
                    AtomEnum::WM_TRANSIENT_FOR,
                    AtomEnum::WINDOW,
                    &[parent],
                )
                .unwrap();
        }
        if let Some(ty) = window_type {
            let prop = self.atom("_NET_WM_WINDOW_TYPE");
            let value = self.atom(ty);
            self.conn
                .change_property32(PropMode::REPLACE, win, prop, AtomEnum::ATOM, &[value])
                .unwrap();
        }
        self.conn.map_window(win).unwrap();
        self.conn.flush().unwrap();
        win
    }

    /// Map an override-redirect window (how X11 toolkits draw menus) at root coordinates.
    fn open_menu(&self, x: i16, y: i16, w: u16, h: u16, window_type: Option<&str>) -> Window {
        let screen = &self.conn.setup().roots[self.screen];
        let win = self.conn.generate_id().unwrap();
        self.conn
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                win,
                screen.root,
                x,
                y,
                w,
                h,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new()
                    .background_pixel(screen.black_pixel)
                    .override_redirect(1)
                    .event_mask(EventMask::BUTTON_PRESS),
            )
            .unwrap();
        if let Some(ty) = window_type {
            let (property, ty) = (self.atom("_NET_WM_WINDOW_TYPE"), self.atom(ty));
            self.conn
                .change_property32(PropMode::REPLACE, win, property, AtomEnum::ATOM, &[ty])
                .unwrap();
        }
        self.conn.map_window(win).unwrap();
        self.conn.flush().unwrap();
        win
    }

    /// An app's own notification, as Steam's: it says that it is no window to work in, names no
    /// parent, and slides up from below the screen to (`x`, `y`).
    fn open_toast(&self, x: i16, y: i16, w: u16, h: u16) -> Window {
        let below = self.conn.setup().roots[self.screen].height_in_pixels as i16;
        let win = self.open_menu(x, below, w, h, Some(UTILITY));
        for step in (0..4).rev() {
            std::thread::sleep(Duration::from_millis(30));
            let at = ConfigureWindowAux::new().y(i32::from(y + (below - y) / 4 * step));
            self.conn.configure_window(win, &at).unwrap();
            self.conn.flush().unwrap();
        }
        win
    }

    /// `_NET_WM_STATE` with `_NET_WM_STATE_FULLSCREEN`: 1 adds it, 0 removes it.
    fn request_fullscreen(&self, win: Window, action: u32) {
        let root = self.conn.setup().roots[self.screen].root;
        let state = self.atom("_NET_WM_STATE_FULLSCREEN");
        let data = [action, state, 0, 1, 0];
        let event = ClientMessageEvent::new(32, win, self.atom("_NET_WM_STATE"), data);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        self.conn.send_event(false, root, mask, event).unwrap();
        self.conn.flush().unwrap();
    }

    /// `_NET_WM_STATE` with both directions of maximised: 1 adds them, 0 removes them.
    fn request_maximised(&self, win: Window, action: u32) {
        let [vert, horz] =
            ["VERT", "HORZ"].map(|d| self.atom(&format!("_NET_WM_STATE_MAXIMIZED_{d}")));
        self.ask_root(win, "_NET_WM_STATE", [action, vert, horz, 1, 0]);
    }

    /// As `XIconifyWindow`.
    fn iconify(&self, win: Window) {
        self.ask_root(win, "WM_CHANGE_STATE", [3, 0, 0, 0, 0]);
    }

    fn ask_root(&self, win: Window, message: &str, data: [u32; 5]) {
        let event = ClientMessageEvent::new(32, win, self.atom(message), data);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        self.conn
            .send_event(false, self.root(), mask, event)
            .unwrap();
        self.conn.flush().unwrap();
    }

    /// Whether the atoms in `property` of `win` include `name`.
    fn has_atom(&self, win: Window, property: &str, name: &str) -> bool {
        let reply = (self.conn)
            .get_property(false, win, self.atom(property), AtomEnum::ATOM, 0, 32)
            .unwrap()
            .reply()
            .unwrap();
        let wanted = self.atom(name);
        reply
            .value32()
            .is_some_and(|mut atoms| atoms.any(|a| a == wanted))
    }

    /// Drain events; the position of a button press on `win`, if one arrived.
    fn button_press_on(&self, win: Window) -> Option<(i16, i16)> {
        let mut found = None;
        while let Some(ev) = self.conn.poll_for_event().unwrap() {
            if let Event::ButtonPress(b) = ev
                && b.event == win
            {
                found = Some((b.event_x, b.event_y));
            }
        }
        found
    }

    /// Press and release A until `win` is the one that gets the press.
    fn expect_key_on(&self, comp: &HeadlessCompositor, win: Window) {
        wait_for("a key in an X11 window", Duration::from_secs(10), || {
            comp.run_command("poise_key 30 1");
            comp.run_command("poise_key 30 0");
            std::thread::sleep(Duration::from_millis(50));
            let mut got = None;
            while let Some(ev) = self.conn.poll_for_event().unwrap() {
                if let Event::KeyPress(key) = ev {
                    got = (key.event == win).then_some(());
                }
            }
            got
        });
    }

    /// Wait until the X server reports keyboard focus entering `win`.
    pub(crate) fn wait_focus_in(&self, win: Window, timeout: Duration) -> bool {
        let mut patience = patience(timeout);
        while !patience.exhausted() {
            while let Some(ev) = self.conn.poll_for_event().unwrap() {
                if let Event::FocusIn(f) = ev
                    && f.event == win
                {
                    return true;
                }
            }
            // The focus may already be set before we started listening.
            if let Ok(reply) = self.conn.get_input_focus().unwrap().reply()
                && reply.focus == win
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }
}

#[test]
fn x11_clients_tile_float_match_criteria_and_take_focus() {
    if !xwayland_available() {
        return;
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "poise_backend::xwayland=debug".into()),
        )
        .with_test_writer()
        .try_init();
    let mut config = PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.border_width = 0.0;
    config.appearance.animate_layout = false;
    config.xwayland = XwaylandMode::Enable;
    config.window_rules.push(WindowRule {
        class: Some("PoiseX11Float".into()),
        floating: Some(true),
        ..WindowRule::default()
    });
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);

    // Lazy: a display is reserved but nothing runs before an X11 client connects.
    let status: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_xwayland")).unwrap();
    let display = status[0]["display"]
        .as_str()
        .unwrap_or_else(|| panic!("no X display reserved: {status}"))
        .to_string();
    assert_eq!(status[0]["running"], false, "{status}");

    // A Wayland window first, so the X11 window has to share the workspace with it.
    let mut wl = WaylandTestClient::connect(&comp.wayland_socket);
    wl.open_toplevel("wayland-native", "foot");

    let x = X11Client::connect(&display);
    let status: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_xwayland")).unwrap();
    assert_eq!(status[0]["running"], true, "{status}");

    // 1. A normal X11 window joins the i3 tree as a tile and takes focus.
    let main = x.open("x11 main", "PoiseX11Test", None, None);
    let (node, floating) = wait_for("tiled X11 window", Duration::from_secs(20), || {
        wl.pump(Duration::from_millis(10));
        x11_window(&comp, "PoiseX11Test").filter(|(n, _)| n.rect.width == 640)
    });
    assert!(!floating, "a normal X11 window tiles");
    assert_eq!(
        node.app_id, None,
        "X11 windows have no app_id (Sway semantics)"
    );
    assert_eq!(node.name.as_deref(), Some("x11 main"));
    let listed = CaptureClient::connect(&comp.wayland_socket).listed();
    let identifier = node.foreign_toplevel_identifier.as_ref();
    assert_eq!(
        identifier.and_then(|id| listed.get(id)).map(String::as_str),
        Some("x11 main"),
        "the tree and the toplevel list name an X11 window alike: {listed:?}"
    );
    assert_eq!((node.rect.width, node.rect.height), (640, 720));
    assert!(node.focused, "the new X11 window is focused");
    assert!(
        x.wait_focus_in(main, Duration::from_secs(10)),
        "X11 client never received keyboard focus"
    );

    // 2. Sway criteria address X11 windows by class.
    let reply = comp.run_command(r#"[class="PoiseX11Test"] focus"#);
    assert!(reply.contains("\"success\": true"), "{reply}");
    let reply = comp.run_command(r#"[shell="xwayland"] focus"#);
    assert!(reply.contains("\"success\": true"), "{reply}");

    // 3. A menu (override-redirect) stays out of the tree, is drawn where the client put it
    // relative to its window, and takes clicks there. X11 root coordinates are not Poise's global
    // ones (Wayland never tells satellite where a toplevel is), so do what toolkits do: translate
    // a window-local position (60,100) to root coordinates first.
    let windows_in_tree = || {
        let mut out = Vec::new();
        all_windows(&comp.get_tree(), false, &mut out);
        out.len()
    };
    let before = windows_in_tree();
    let root = x.conn.setup().roots[x.screen].root;
    let at = x
        .conn
        .translate_coordinates(main, root, 60, 100)
        .unwrap()
        .reply()
        .unwrap();
    let menu = x.open_menu(at.dst_x, at.dst_y, 120, 80, None);
    // Menu-local (50,40) in Poise's global coordinates.
    let click = format!(
        "poise_click {} {}",
        node.rect.x + 60 + 50,
        node.rect.y + 100 + 40
    );
    let pos = wait_for("click on the X11 menu", Duration::from_secs(20), || {
        let _ = comp.run_command(&click);
        std::thread::sleep(Duration::from_millis(50));
        x.button_press_on(menu)
    });
    assert_eq!(
        pos,
        (50, 40),
        "menu drawn at the position the client asked for"
    );
    assert_eq!(windows_in_tree(), before, "menus never join the i3 tree");
    // The keyboard stays on its window, and goes to the menu when the app grabs it in X11, as Wine
    // and GTK do.
    let mask = EventMask::FOCUS_CHANGE | EventMask::STRUCTURE_NOTIFY | EventMask::KEY_PRESS;
    let keys = ChangeWindowAttributesAux::new().event_mask(mask);
    x.conn.change_window_attributes(main, &keys).unwrap();
    let focus = x.conn.get_input_focus().unwrap().reply().unwrap().focus;
    assert_eq!(focus, main, "an X11 menu leaves the focus on its window");
    x.expect_key_on(&comp, main);
    let (sync, now) = (GrabMode::ASYNC, x11rb::CURRENT_TIME);
    let grab = x.conn.grab_keyboard(false, menu, now, sync, sync).unwrap();
    assert_eq!(grab.reply().unwrap().status, GrabStatus::SUCCESS);
    x.expect_key_on(&comp, menu);
    x.conn.ungrab_keyboard(now).unwrap();
    x.conn.flush().unwrap();
    x.expect_key_on(&comp, main);
    let (node, _) = x11_window(&comp, "PoiseX11Test").expect("the window");
    assert!(node.focused, "its window is the focused one");
    x.conn.destroy_window(menu).unwrap();
    x.conn.flush().unwrap();

    // 4. A transient dialog floats.
    let _dialog = x.open(
        "x11 dialog",
        "PoiseX11Dialog",
        Some(main),
        Some("_NET_WM_WINDOW_TYPE_DIALOG"),
    );
    let (_, floating) = wait_for("X11 dialog", Duration::from_secs(20), || {
        x11_window(&comp, "PoiseX11Dialog")
    });
    assert!(floating, "a transient X11 dialog floats");

    // 5. `for_window [class=...]` rules apply to X11 windows.
    let _ruled = x.open("x11 ruled", "PoiseX11Float", None, None);
    let (_, floating) = wait_for("X11 ruled window", Duration::from_secs(20), || {
        x11_window(&comp, "PoiseX11Float")
    });
    assert!(floating, "for_window [class=PoiseX11Float] floating enable");

    // 6. A game asks for fullscreen the X11 way (EWMH), gets the whole output, and gives it back.
    for (on, mode) in [(1, 1), (0, 0)] {
        x.request_fullscreen(main, on);
        wait_for("X11 fullscreen change", Duration::from_secs(20), || {
            wl.pump(Duration::from_millis(10));
            let (node, _) = x11_window(&comp, "PoiseX11Test")?;
            let size = x.conn.get_geometry(main).unwrap().reply().unwrap();
            let full = (size.width, size.height) == (1280, 720);
            (node.fullscreen_mode == mode && full == (on == 1)).then_some(())
        });
    }
}

/// The buttons that an X11 app draws itself (Steam). On an ordinary workspace, as a tile first.
#[test]
fn x11_window_buttons_work_on_a_floating_window() {
    if !xwayland_available() {
        return;
    }
    let mut config = PoiseConfig::default();
    config.appearance.animate_layout = false;
    config.xwayland = XwaylandMode::Enable;
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    let status: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_xwayland")).unwrap();
    let x = X11Client::connect(status[0]["display"].as_str().expect("display"));
    let long = Duration::from_secs(20);
    let win = x.open("buttons", "PoiseX11Buttons", None, None);
    let node = || x11_window(&comp, "PoiseX11Buttons").map(|(n, _)| n);
    let tile = wait_for("the window", long, node);

    let allowed = |action: &str| {
        x.has_atom(
            win,
            "_NET_WM_ALLOWED_ACTIONS",
            &format!("_NET_WM_ACTION_{action}"),
        )
    };
    let state = |state: &str| x.has_atom(win, "_NET_WM_STATE", &format!("_NET_WM_STATE_{state}"));
    let width = || x.conn.get_geometry(win).unwrap().reply().unwrap().width;
    let until = |what: &str, done: &dyn Fn() -> bool| {
        wait_for(what, long, || done().then_some(()));
    };
    until("what a tile may do", &|| allowed("FULLSCREEN"));
    assert!(!allowed("MAXIMIZE_VERT") && !allowed("MINIMIZE"));
    x.request_maximised(win, 1);
    x.iconify(win);
    // Answered after those, which changed nothing.
    x.request_fullscreen(win, 1);
    until("fullscreen", &|| state("FULLSCREEN"));
    x.request_fullscreen(win, 0);
    until("a tile again", &|| {
        !state("FULLSCREEN") && node().is_some_and(|n| n.rect == tile.rect)
    });
    assert!(!state("MAXIMIZED_VERT") && !state("HIDDEN"));

    let _ = comp.run_command("[class=PoiseX11Buttons] floating enable");
    until("what a floating window may do", &|| {
        allowed("MAXIMIZE_VERT") && allowed("MAXIMIZE_HORZ") && allowed("MINIMIZE")
    });
    assert!(!state("MAXIMIZED_VERT") && !state("HIDDEN"));
    let floating = node().expect("shown").rect;
    assert!(floating.width < tile.rect.width);
    let own = width();

    x.request_maximised(win, 1);
    until("maximised", &|| {
        state("MAXIMIZED_VERT") && state("MAXIMIZED_HORZ") && width() > 1200
    });
    x.request_maximised(win, 0);
    until("its own size", &|| {
        !state("MAXIMIZED_VERT") && width() == own
    });
    assert_eq!(node().expect("shown").rect, floating);

    let focused = || node().is_some_and(|n| n.focused);
    for _ in 0..2 {
        x.iconify(win);
        until("minimised, and told", &|| !focused() && state("HIDDEN"));
        let _ = comp.run_command("scratchpad show");
        until("back, and told", &|| focused() && !state("HIDDEN"));
        assert_eq!(node().expect("shown").rect, floating);
    }

    // An app that closes to the tray: its window is gone, and opens again.
    x.conn.unmap_window(win).unwrap();
    x.conn.flush().unwrap();
    until("closed", &|| node().is_none());
    x.conn.map_window(win).unwrap();
    x.conn.flush().unwrap();
    until("open again", &|| node().is_some());
}

fn with_xwayland() -> PoiseConfig {
    let mut config = PoiseConfig::default();
    config.appearance.animate_layout = false;
    config.xwayland = XwaylandMode::Enable;
    config
}

fn x11_client(comp: &HeadlessCompositor) -> X11Client {
    let status: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_xwayland")).unwrap();
    X11Client::connect(status[0]["display"].as_str().expect("display"))
}

/// What an X11 app shows by itself, while nobody uses the app, is where the app put it: over the
/// windows, without the focus, and no window of Poise. The app puts it at `at`, and the click that
/// should be 10 and 20 pixels into it goes to `click`. `before` runs with the app's connection.
/// Returns the window that was in use all the time.
fn toast_shows_by_itself(
    comp: &HeadlessCompositor,
    at: (i16, i16),
    click: (i32, i32),
    before: impl FnOnce(&X11Client),
) -> IpcTreeNode {
    let x = x11_client(comp);
    before(&x);
    let _ = comp.run_command("workspace 5");
    let mut wl = WaylandTestClient::connect(&comp.wayland_socket);
    wl.open_toplevel("in use", "foot");
    let windows = || {
        let mut out = Vec::new();
        all_windows(&comp.get_tree(), false, &mut out);
        let about = |(n, floating): (IpcTreeNode, bool)| (n.name, n.focused, floating);
        out.into_iter().map(about).collect::<Vec<_>>()
    };
    let in_use = (Some("in use".to_owned()), true, false);
    wait_for("the focus", Duration::from_secs(20), || {
        wl.pump(Duration::from_millis(10));
        windows().contains(&in_use).then_some(())
    });
    let usual = windows();

    let toast = x.open_toast(at.0, at.1, 425, 105);
    let click = format!("poise_click {} {}", click.0, click.1);
    let pos = wait_for("click on the toast", Duration::from_secs(20), || {
        assert_eq!(windows(), usual, "a toast is no window, and takes no focus");
        let _ = comp.run_command(&click);
        wl.pump(Duration::from_millis(50));
        x.button_press_on(toast)
    });
    assert_eq!(pos, (10, 20), "where the app put it");
    assert_eq!(windows(), usual, "nor after a click");
    let mut out = Vec::new();
    all_windows(&comp.get_tree(), false, &mut out);
    let in_use = out.into_iter().find(|(n, _)| n.focused);
    in_use.expect("the window in use").0
}

#[test]
fn x11_toast_without_an_x11_window_in_use_before() {
    if xwayland_available() {
        let comp = HeadlessCompositor::start_with_config(1280, 720, with_xwayland());
        toast_shows_by_itself(&comp, (840, 600), (850, 620), |_| {});
    }
}

#[test]
fn x11_toast_while_the_window_of_its_app_is_hidden() {
    if xwayland_available() {
        let comp = HeadlessCompositor::start_with_config(1280, 720, with_xwayland());
        toast_shows_by_itself(&comp, (840, 600), (850, 620), |x| {
            let main = x.open("its app", "PoiseX11Main", None, None);
            assert!(x.wait_focus_in(main, Duration::from_secs(10)));
        });
    }
}

#[test]
fn x11_toast_over_the_fullscreen_window_of_another_app() {
    if xwayland_available() {
        let comp = HeadlessCompositor::start_with_config(1280, 720, with_xwayland());
        let other = x11_client(&comp);
        let main = other.open("another app", "PoiseX11Other", None, None);
        assert!(other.wait_focus_in(main, Duration::from_secs(10)));
        let _ = comp.run_command("for_window [app_id=foot] fullscreen enable");
        let in_use = toast_shows_by_itself(&comp, (840, 600), (850, 620), |_| {});
        assert_eq!(in_use.fullscreen_mode, 1);
    }
}

/// In X11 an output begins at its place in Poise, and has all its pixels.
#[test]
fn x11_toast_on_a_dense_second_output() {
    if xwayland_available() {
        let comp = HeadlessCompositor::start_with_two_outputs(1280, 720, with_xwayland());
        let _ = comp.run_command("output HEADLESS-1 scale 2 pos 0 0");
        let _ = comp.run_command("output HEADLESS-2 scale 2 pos 640 0");
        let _ = comp.run_command("focus output HEADLESS-2");
        toast_shows_by_itself(&comp, (640 + 840, 600), (640 + 425, 310), |_| {});
    }
}

/// Apps have menus of the same kind as a toast, and place them by their own window, whose place
/// they do not know.
#[test]
fn x11_utility_menu_opens_at_the_window_in_use() {
    if !xwayland_available() {
        return;
    }
    let comp = HeadlessCompositor::start_with_config(1280, 720, with_xwayland());
    let mut wl = WaylandTestClient::connect(&comp.wayland_socket);
    wl.open_toplevel("to the left", "foot");
    let x = x11_client(&comp);
    let main = x.open("its app", "PoiseX11Main", None, None);
    let node = wait_for("the window", Duration::from_secs(20), || {
        wl.pump(Duration::from_millis(10));
        x11_window(&comp, "PoiseX11Main").filter(|(n, _)| n.rect.x > 600)
    });
    assert!(x.wait_focus_in(main, Duration::from_secs(10)));
    let menu = x.open_menu(60, 100, 120, 80, Some(UTILITY));
    let inside = node.0.rect;
    let click = format!("poise_click {} {}", inside.x + 110, inside.y + 140);
    let pos = wait_for("click on the menu", Duration::from_secs(20), || {
        let _ = comp.run_command(&click);
        std::thread::sleep(Duration::from_millis(50));
        x.button_press_on(menu)
    });
    // The borders of the window are in the way of an exact place.
    assert!(
        (pos.0 - 50).abs() <= 5 && (pos.1 - 40).abs() <= 40,
        "{pos:?}"
    );
}
