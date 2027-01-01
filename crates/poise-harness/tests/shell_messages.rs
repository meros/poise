//! Every message about windows, menus, panels and the lock that an app gets, in order, and each mistake that
//! ends an app with the error that it is told.
//!
//! Apps count on more of this than the protocols promise, so a change here is one that every app
//! sees. The lists are in `told/`. `POISE_UPDATE_GOLDENS=1` writes them anew: look at each line that
//! changed.

use std::fmt::Write as _;
use std::path::Path;

use poise_harness::HeadlessCompositor;
use poise_harness::common::{run, still_config};
use poise_harness::raw_client::{A, Event, RawClient, Window};

const SHELL: [&str; 8] = [
    "xdg_surface",
    "xdg_toplevel",
    "xdg_popup",
    "zxdg_toplevel_decoration_v1",
    "xdg_dialog_v1",
    "zwlr_layer_surface_v1",
    "ext_session_lock_v1",
    "ext_session_lock_surface_v1",
];

fn desk() -> HeadlessCompositor {
    HeadlessCompositor::start_with_config(1280, 720, still_config())
}

/// The names of the numbers in argument `i`. Their order means nothing to an app.
fn names(e: &Event, i: usize, names: &[&str]) -> String {
    let mut list = e.list(i);
    list.sort_unstable();
    let name = |n: &u32| format!(" {}", names[*n as usize - 1]);
    list.iter().map(name).collect()
}

/// `toplevel 600x700 activated tiled_left`. A serial is left out: [`RawClient`] checks those.
fn line(e: &Event) -> String {
    const STATES: [&str; 9] = [
        "maximized",
        "fullscreen",
        "resizing",
        "activated",
        "tiled_left",
        "tiled_right",
        "tiled_top",
        "tiled_bottom",
        "suspended",
    ];
    const CAN: [&str; 4] = ["window_menu", "maximize", "fullscreen", "minimize"];
    match (&*e.interface, &*e.name) {
        ("xdg_toplevel", "configure") => {
            let states = names(e, 2, &STATES);
            format!("toplevel {}x{}{states}", e.int(0), e.int(1))
        }
        ("xdg_toplevel", "configure_bounds") => format!("bounds {}x{}", e.int(0), e.int(1)),
        ("xdg_toplevel", "wm_capabilities") => format!("can{}", names(e, 0, &CAN)),
        ("xdg_popup", "configure") => format!(
            "popup {}x{} at {},{}",
            e.int(2),
            e.int(3),
            e.int(0),
            e.int(1)
        ),
        ("xdg_popup", "repositioned") => format!("repositioned {}", e.word(0)),
        ("zxdg_toplevel_decoration_v1", "configure") => {
            let by = ["?", "the app", "Poise"][e.word(0) as usize];
            format!("title bar by {by}")
        }
        ("zwlr_layer_surface_v1", "configure") => format!("layer {}x{}", e.word(1), e.word(2)),
        ("ext_session_lock_surface_v1", "configure") => {
            format!("lock surface {}x{}", e.word(1), e.word(2))
        }
        ("xdg_surface", "configure") => "configure".into(),
        (interface, name) => format!("{interface}.{name}"),
    }
}

/// What an app does, and what it is told after each step.
struct Script {
    app: RawClient,
    text: String,
}

impl Script {
    fn new(comp: &HeadlessCompositor) -> Self {
        let mut app = RawClient::connect(&comp.wayland_socket);
        // Who wants to ack does so by hand.
        app.polite = false;
        Self {
            app,
            text: String::new(),
        }
    }

    /// `what` was done: note it, and what came of it.
    fn step(&mut self, what: &str) {
        self.app.roundtrip();
        writeln!(self.text, "{what}").unwrap();
        for e in &self.app.events {
            if SHELL.contains(&&*e.interface) {
                writeln!(self.text, "    {}", line(e)).unwrap();
            }
        }
        self.app.events.clear();
    }

    /// The serial of the newest configure of `xdg`, from before the step is noted.
    fn serial(&mut self, xdg: u32) -> u32 {
        self.app.roundtrip();
        let last = self.app.of(xdg, "configure").last();
        last.expect("a configure").word(0)
    }

    fn ack(&mut self, object: u32, serial: u32) {
        self.app.call(object, "ack_configure", vec![A::U(serial)]);
    }

    fn commit(&mut self, surface: u32) {
        self.app.call(surface, "commit", vec![]);
    }

    fn empty(&mut self, surface: u32) {
        let nothing = vec![A::O(0), A::I(0), A::I(0)];
        self.app.call(surface, "attach", nothing);
        self.commit(surface);
    }

    fn draw(&mut self, surface: u32, w: i32, h: i32) {
        self.app.draw(surface, w, h, 0xff33_66aa);
    }

    fn compare(&self, list: &str) {
        compare(list, &self.text);
    }
}

#[track_caller]
pub(crate) fn compare(list: &str, text: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/told/{list}.txt"));
    if std::env::var_os("POISE_UPDATE_GOLDENS").is_some() {
        std::fs::write(&path, text).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap_or_default();
    for (n, (want, got)) in want.lines().zip(text.lines()).enumerate() {
        assert_eq!(got, want, "line {} of told/{list}.txt\n\n{text}", n + 1);
    }
    assert_eq!(
        text.lines().count(),
        want.lines().count(),
        "told/{list}.txt\n\n{text}"
    );
}

/// A window without its first commit. `version` is that of `xdg_wm_base`.
fn toplevel_of(app: &mut RawClient, version: u32) -> Window {
    let name = app.globals["xdg_wm_base"][0].0;
    let shell = app.bind("xdg_wm_base", name, version);
    let surface = app.surface();
    let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
    let role = app.call(xdg, "get_toplevel", vec![]);
    Window { surface, xdg, role }
}

fn toplevel(app: &mut RawClient) -> Window {
    let shell = app.global("xdg_wm_base");
    let surface = app.surface();
    let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
    let role = app.call(xdg, "get_toplevel", vec![]);
    Window { surface, xdg, role }
}

/// An app that does everything right, with a window.
fn neighbour(comp: &HeadlessCompositor) -> (RawClient, Window) {
    let mut app = RawClient::connect(&comp.wayland_socket);
    let w = app.window("neighbour");
    (app, w)
}

impl Script {
    /// An open window that fills the screen, of which nothing is noted.
    fn open(&mut self) -> Window {
        let w = toplevel(&mut self.app);
        self.commit(w.surface);
        let serial = self.serial(w.xdg);
        self.ack(w.xdg, serial);
        self.draw(w.surface, 200, 100);
        self.app.roundtrip();
        if let Some(last) = self.app.of(w.xdg, "configure").last().map(|e| e.word(0))
            && last != serial
        {
            self.ack(w.xdg, last);
            self.commit(w.surface);
            self.app.roundtrip();
        }
        self.app.events.clear();
        w
    }

    fn positioner(&mut self, w: i32, h: i32) -> u32 {
        let app = &mut self.app;
        let shell = app.global("xdg_wm_base");
        let positioner = app.call(shell, "create_positioner", vec![]);
        app.call(positioner, "set_size", vec![A::I(w), A::I(h)]);
        let rect = vec![A::I(10), A::I(20), A::I(30), A::I(40)];
        app.call(positioner, "set_anchor_rect", rect);
        positioner
    }

    fn popup(&mut self, parent: u32, positioner: u32) -> Window {
        let app = &mut self.app;
        let shell = app.global("xdg_wm_base");
        let surface = app.surface();
        let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let role = app.call(xdg, "get_popup", vec![A::O(parent), A::O(positioner)]);
        Window { surface, xdg, role }
    }

    fn layer(&mut self, layer: u32) -> (u32, u32) {
        let app = &mut self.app;
        let shell = app.global("zwlr_layer_shell_v1");
        let surface = app.surface();
        let args = vec![A::O(surface), A::O(0), A::U(layer), A::S("panel")];
        (surface, app.call(shell, "get_layer_surface", args))
    }
}

#[test]
fn a_window_from_first_to_last() {
    let comp = desk();
    let mut s = Script::new(&comp);
    let w = toplevel(&mut s.app);
    s.step("a toplevel is made");
    s.commit(w.surface);
    let first = s.serial(w.xdg);
    s.step("first commit");
    s.ack(w.xdg, first);
    s.draw(w.surface, 200, 100);
    s.step("ack, and the first picture");
    s.draw(w.surface, 200, 100);
    s.step("another picture");

    let (mut other, second) = neighbour(&comp);
    s.step("another window opens beside it");
    other.close_window(second);
    other.roundtrip();
    let last = s.serial(w.xdg);
    s.step("that one closes, and no size was acked");
    s.ack(w.xdg, last);
    s.commit(w.surface);
    s.step("ack of the last one only");

    s.empty(w.surface);
    s.step("hidden, with an empty buffer");
    s.commit(w.surface);
    let again = s.serial(w.xdg);
    s.step("first commit again");
    s.ack(w.xdg, again);
    s.draw(w.surface, 200, 100);
    s.step("ack, and a picture");

    s.app.close_window(w);
    s.step("destroyed");
    s.compare("window");
}

/// The last thing that is told of a size counts, however many were open.
#[test]
fn sizes_that_come_faster_than_the_app_answers() {
    let comp = desk();
    let mut s = Script::new(&comp);
    let w = s.open();
    run(&comp, "floating enable, resize set 400 px 300 px");
    s.step("floating, 400 x 300");
    run(&comp, "resize set 500 px 300 px");
    let middle = s.serial(w.xdg);
    s.step("500 x 300, and nothing was acked");
    run(&comp, "resize set 600 px 300 px");
    let last = s.serial(w.xdg);
    s.step("600 x 300");
    s.ack(w.xdg, middle);
    s.draw(w.surface, 500, 300);
    s.step("ack and picture of 500 x 300");
    run(&comp, "resize set 600 px 300 px");
    s.step("600 x 300 once more");
    s.ack(w.xdg, last);
    s.draw(w.surface, 600, 300);
    s.step("ack and picture of 600 x 300");
    run(&comp, "resize set 600 px 300 px");
    s.step("600 x 300 once more");
    s.ack(w.xdg, last);
    let error = disconnected(&mut s.app);
    writeln!(s.text, "the same ack again\n    {error}").unwrap();
    s.compare("sizes");
}

#[test]
fn what_an_app_asks_for_is_answered() {
    let comp = desk();
    let mut s = Script::new(&comp);
    let w = s.open();
    for request in ["set_fullscreen", "unset_fullscreen"] {
        for again in ["", " again"] {
            let none = vec![A::O(0)];
            let args = if request == "set_fullscreen" {
                none
            } else {
                vec![]
            };
            s.app.call(w.role, request, args);
            s.step(&format!("{request}{again}"));
        }
    }
    for request in ["set_maximized", "unset_maximized", "set_minimized"] {
        s.app.call(w.role, request, vec![]);
        s.step(request);
    }
    s.app
        .call(w.role, "set_min_size", vec![A::I(300), A::I(200)]);
    s.app
        .call(w.role, "set_max_size", vec![A::I(300), A::I(200)]);
    s.commit(w.surface);
    s.step("one size only");
    s.app.call(w.role, "set_title", vec![A::S("new")]);
    s.app.call(w.role, "set_app_id", vec![A::S("new")]);
    s.step("a title and an app id");

    let early = toplevel(&mut s.app);
    s.app.call(early.role, "set_fullscreen", vec![A::O(0)]);
    s.step("another window asks for fullscreen before its first commit");
    s.commit(early.surface);
    s.step("its first commit");
    s.app.call(early.role, "unset_fullscreen", vec![]);
    s.step("unset_fullscreen before its first picture");
    s.app.call(early.role, "set_maximized", vec![]);
    s.step("set_maximized before its first picture");
    s.app.call(early.role, "set_minimized", vec![]);
    s.step("set_minimized before its first picture");
    s.compare("asked");
}

#[test]
fn who_draws_the_title_bar_is_told_ahead_of_the_size() {
    let comp = desk();
    let mut s = Script::new(&comp);
    let manager = s.app.global("zxdg_decoration_manager_v1");
    let get = |s: &mut Script, w: Window| {
        s.app
            .call(manager, "get_toplevel_decoration", vec![A::O(w.role)])
    };
    let w = toplevel(&mut s.app);
    let bar = get(&mut s, w);
    s.step("before the first commit");
    s.commit(w.surface);
    let serial = s.serial(w.xdg);
    s.step("first commit");
    s.ack(w.xdg, serial);
    s.draw(w.surface, 200, 100);
    s.step("ack, and the first picture");
    for (mode, name) in [(1, "the app"), (1, "the app"), (2, "Poise"), (2, "Poise")] {
        s.app.call(bar, "set_mode", vec![A::U(mode)]);
        s.step(&format!("wanted: by {name}"));
    }
    s.app.call(bar, "set_mode", vec![A::U(1)]);
    s.step("wanted: by the app");
    s.app.call(bar, "unset_mode", vec![]);
    s.step("unset_mode");
    s.app.call(bar, "destroy", vec![]);
    s.step("the decoration is destroyed");
    let bar = get(&mut s, w);
    s.step("another decoration");
    s.app.call(bar, "set_mode", vec![A::U(1)]);
    s.step("wanted: by the app");
    s.empty(w.surface);
    s.step("hidden");
    s.commit(w.surface);
    s.step("first commit again");

    let late = s.open();
    get(&mut s, late);
    s.step("a decoration for an open window");
    let wish = toplevel(&mut s.app);
    let bar = get(&mut s, wish);
    s.app.call(bar, "set_mode", vec![A::U(1)]);
    s.step("wanted before the first commit: by the app");
    s.commit(wish.surface);
    s.step("its first commit");
    s.compare("decoration");
}

/// A dialog, and that it is modal, is no news to the app itself.
#[test]
fn a_dialog_is_told_nothing_of_it() {
    let comp = desk();
    let mut s = Script::new(&comp);
    let parent = s.open();
    let w = toplevel(&mut s.app);
    let manager = s.app.global("xdg_wm_dialog_v1");
    let dialog = s.app.call(manager, "get_xdg_dialog", vec![A::O(w.role)]);
    s.app.call(w.role, "set_parent", vec![A::O(parent.role)]);
    s.app.call(dialog, "set_modal", vec![]);
    s.step("a modal dialog is made");
    s.commit(w.surface);
    let serial = s.serial(w.xdg);
    s.step("first commit");
    s.ack(w.xdg, serial);
    s.draw(w.surface, 200, 100);
    s.step("ack, and the first picture");
    s.app.call(dialog, "unset_modal", vec![]);
    s.step("unset_modal");
    s.app.call(dialog, "set_modal", vec![]);
    s.step("set_modal");
    s.app.call(dialog, "destroy", vec![]);
    s.step("the dialog object is destroyed");
    s.app.call(w.role, "set_parent", vec![A::O(0)]);
    s.step("no parent");
    s.compare("dialog");
}

#[test]
fn a_menu_from_first_to_last() {
    let comp = desk();
    let mut s = Script::new(&comp);
    let w = s.open();
    let at = s.positioner(60, 50);
    let menu = s.popup(w.xdg, at);
    s.step("a popup is made");
    s.commit(menu.surface);
    s.step("first commit");
    s.draw(menu.surface, 60, 50);
    s.step("a picture, and nothing was acked");

    let lower = s.positioner(70, 50);
    s.app.call(lower, "set_anchor", vec![A::U(2)]);
    s.app.call(lower, "set_gravity", vec![A::U(2)]);
    let args = vec![A::O(lower), A::U(77)];
    s.app.call(menu.role, "reposition", args);
    let moved = s.serial(menu.xdg);
    s.step("reposition");
    s.ack(menu.xdg, moved);
    s.draw(menu.surface, 70, 50);
    s.step("ack, and a picture");

    let inner = s.popup(menu.xdg, at);
    s.commit(inner.surface);
    let serial = s.serial(inner.xdg);
    s.step("a menu in the menu");
    s.ack(inner.xdg, serial);
    s.draw(inner.surface, 60, 50);
    s.step("ack, and a picture");
    s.app.call(inner.role, "destroy", vec![]);
    s.step("its popup is destroyed");
    s.empty(inner.surface);
    s.step("its surface is emptied");
    s.app.call(inner.xdg, "destroy", vec![]);
    let shell = s.app.global("xdg_wm_base");
    let args = vec![A::O(inner.surface)];
    let xdg = s.app.call(shell, "get_xdg_surface", args);
    let args = vec![A::O(menu.xdg), A::O(at)];
    s.app.call(xdg, "get_popup", args);
    s.commit(inner.surface);
    s.step("a popup on the same surface again");

    s.empty(menu.surface);
    s.step("the first menu is hidden, with an empty buffer");
    s.commit(menu.surface);
    s.step("its first commit again");
    s.compare("menu");
}

/// A press outside ends a menu that took a grab.
#[test]
fn a_menu_with_a_grab_is_told_that_it_is_over() {
    let comp = desk();
    let mut s = Script::new(&comp);
    let w = s.open();
    let seat = s.app.global("wl_seat");
    let at = s.positioner(60, 50);
    let mut parent = w.xdg;
    for name in ["a menu with a grab", "one in it"] {
        let menu = s.popup(parent, at);
        s.app.call(menu.role, "grab", vec![A::O(seat), A::U(1)]);
        s.commit(menu.surface);
        let serial = s.serial(menu.xdg);
        s.ack(menu.xdg, serial);
        s.draw(menu.surface, 60, 50);
        s.step(name);
        parent = menu.xdg;
    }
    run(&comp, "poise_click 1000 600");
    s.step("a press beside both");
    s.compare("grab");
}

#[test]
fn a_panel_from_first_to_last() {
    let comp = desk();
    let mut s = Script::new(&comp);
    let w = s.open();
    let (surface, bar) = s.layer(2);
    s.app.call(bar, "set_size", vec![A::U(0), A::U(40)]);
    s.app.call(bar, "set_anchor", vec![A::U(1 | 4 | 8)]);
    s.app.call(bar, "set_exclusive_zone", vec![A::I(40)]);
    s.step("a bar is made");
    s.commit(surface);
    let serial = s.serial(bar);
    s.step("first commit: the window makes room");
    s.ack(bar, serial);
    s.draw(surface, 1280, 40);
    s.step("ack, and the first picture");
    s.draw(surface, 1280, 40);
    s.step("another picture");
    s.app.call(bar, "set_size", vec![A::U(0), A::U(60)]);
    s.step("another size is wanted");
    s.commit(surface);
    s.step("and committed");
    s.app.call(bar, "set_exclusive_zone", vec![A::I(0)]);
    s.app.call(
        bar,
        "set_margin",
        vec![A::I(0), A::I(10), A::I(0), A::I(10)],
    );
    s.commit(surface);
    s.step("margins, and no room of its own");
    s.app.call(bar, "set_layer", vec![A::U(3)]);
    s.commit(surface);
    s.step("another layer");

    let at = s.positioner(60, 50);
    let menu = s.popup(0, at);
    s.step("a popup without a parent");
    s.app.call(bar, "get_popup", vec![A::O(menu.role)]);
    s.step("the bar takes it");
    s.commit(menu.surface);
    s.step("its first commit");
    s.app.close_window(menu);

    s.empty(surface);
    s.step("hidden, with an empty buffer");
    s.commit(surface);
    s.step("a commit without a picture");
    s.draw(surface, 1260, 60);
    s.step("a picture");
    s.app.call(bar, "destroy", vec![]);
    s.empty(surface);
    s.step("the layer surface is destroyed, and then emptied");
    let shell = s.app.global("zwlr_layer_shell_v1");
    let args = vec![A::O(surface), A::O(0), A::U(2), A::S("panel")];
    let bar = s.app.call(shell, "get_layer_surface", args);
    s.app.call(bar, "set_size", vec![A::U(200), A::U(100)]);
    s.commit(surface);
    s.step("another one on the same surface");
    let _ = w;
    s.compare("panel");
}

#[test]
fn a_panel_is_told_that_its_screen_is_gone() {
    let comp = desk();
    run(&comp, "poise_add_virtual_output DP-1 1920 1080");
    run(&comp, "focus output DP-1");
    let mut s = Script::new(&comp);
    let (surface, panel) = s.layer(2);
    s.app.call(panel, "set_size", vec![A::U(200), A::U(100)]);
    s.commit(surface);
    s.step("a panel on a second screen");
    run(&comp, "poise_remove_virtual_output DP-1");
    s.step("that screen goes");
    s.app.call(panel, "set_size", vec![A::U(300), A::U(100)]);
    s.commit(surface);
    s.step("it goes on all the same");
    s.compare("closed");
}

/// An app with an older library is told less.
#[test]
fn each_version_is_told_what_it_knows() {
    let comp = desk();
    let mut apps: Vec<(Script, Window)> = (1..=6)
        .map(|version| {
            let mut s = Script::new(&comp);
            let w = toplevel_of(&mut s.app, version);
            s.commit(w.surface);
            let serial = s.serial(w.xdg);
            s.step(&format!("version {version}: first commit"));
            s.ack(w.xdg, serial);
            s.draw(w.surface, 200, 100);
            s.app.roundtrip();
            (s, w)
        })
        .collect();
    // What the later ones did to the earlier ones is of no interest here.
    for (s, w) in &mut apps {
        if s.app.count(w.xdg, "configure") > 0 {
            let last = s.serial(w.xdg);
            s.ack(w.xdg, last);
            s.draw(w.surface, 200, 100);
        }
        s.app.roundtrip();
        s.app.events.clear();
    }
    run(&comp, "workspace 2");
    // They are told after 3 s that nobody sees them. The newest version is told most.
    let (last, w) = apps.last_mut().expect("six");
    let told = |c: &RawClient| c.of(w.role, "configure").any(|e| e.list(2).contains(&9));
    assert!(last.app.wait(told), "it is not told that nobody sees it");
    for (s, _) in &mut apps {
        s.step("    on a hidden workspace for a while");
    }
    let all: String = apps.iter().map(|(s, _)| &*s.text).collect();
    compare("versions", &all);
}

/// Why the server ends `app`, which it has to. Poise's words are left out: they are for people.
#[track_caller]
fn disconnected(app: &mut RawClient) -> String {
    if app.try_roundtrip() {
        return "goes on".into();
    }
    let told = app.error.as_deref().unwrap_or("no reason");
    let code = told.split(':').next().unwrap();
    code.into()
}

/// Every mistake with these protocols that can be made, and whether it ends the app.
#[test]
fn mistakes() {
    type Mistake = (&'static str, fn(&mut Script));
    let all: &[Mistake] = &[
        ("two roles for a surface", |s| {
            let w = s.open();
            s.app.call(w.xdg, "get_toplevel", vec![]);
        }),
        ("a popup on the surface of a window", |s| {
            let w = s.open();
            let at = s.positioner(10, 10);
            s.app.call(w.xdg, "get_popup", vec![A::O(w.xdg), A::O(at)]);
        }),
        ("a popup on the surface of a closed window", |s| {
            let w = s.open();
            s.app.call(w.role, "destroy", vec![]);
            let at = s.positioner(10, 10);
            s.app.call(w.xdg, "get_popup", vec![A::O(0), A::O(at)]);
        }),
        ("a window again on the surface of a closed one", |s| {
            let w = s.open();
            s.app.call(w.role, "destroy", vec![]);
            s.app.call(w.xdg, "get_toplevel", vec![]);
        }),
        ("a second xdg_surface", |s| {
            let w = s.open();
            let shell = s.app.global("xdg_wm_base");
            s.app.call(shell, "get_xdg_surface", vec![A::O(w.surface)]);
        }),
        ("an xdg_surface for a cursor", |s| {
            let surface = s.app.surface();
            let seat = s.app.global("wl_seat");
            let pointer = s.app.call(seat, "get_pointer", vec![]);
            let args = vec![A::U(0), A::O(surface), A::I(0), A::I(0)];
            s.app.call(pointer, "set_cursor", args);
            let shell = s.app.global("xdg_wm_base");
            s.app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        }),
        ("a window on a subsurface", |s| {
            let parent = s.app.surface();
            let surface = s.app.surface();
            let sub = s.app.global("wl_subcompositor");
            let args = vec![A::O(surface), A::O(parent)];
            s.app.call(sub, "get_subsurface", args);
            let shell = s.app.global("xdg_wm_base");
            let xdg = s.app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
            s.app.call(xdg, "get_toplevel", vec![]);
        }),
        ("an xdg_surface for a surface with a picture", |s| {
            let surface = s.app.surface();
            s.draw(surface, 10, 10);
            let shell = s.app.global("xdg_wm_base");
            s.app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        }),
        ("a picture before the first configure", |s| {
            let w = toplevel(&mut s.app);
            s.draw(w.surface, 10, 10);
        }),
        ("a commit of an xdg_surface without a role", |s| {
            let shell = s.app.global("xdg_wm_base");
            let surface = s.app.surface();
            s.app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
            s.commit(surface);
        }),
        ("xdg_surface destroyed before its window", |s| {
            let w = s.open();
            s.app.call(w.xdg, "destroy", vec![]);
        }),
        ("xdg_surface destroyed before its popup", |s| {
            let w = s.open();
            let at = s.positioner(10, 10);
            let menu = s.popup(w.xdg, at);
            s.app.call(menu.xdg, "destroy", vec![]);
        }),
        ("xdg_wm_base destroyed before its surfaces", |s| {
            s.open();
            let shell = s.app.global("xdg_wm_base");
            s.app.call(shell, "destroy", vec![]);
        }),
        ("the surface destroyed before its window", |s| {
            let w = s.open();
            s.app.call(w.surface, "destroy", vec![]);
            s.app.call(w.role, "destroy", vec![]);
            s.app.call(w.xdg, "destroy", vec![]);
        }),
        ("the surface destroyed, then its xdg_surface", |s| {
            let w = s.open();
            s.app.call(w.surface, "destroy", vec![]);
            s.app.call(w.xdg, "destroy", vec![]);
        }),
        ("a window destroyed before its popup", |s| {
            let w = s.open();
            let at = s.positioner(10, 10);
            let menu = s.popup(w.xdg, at);
            s.commit(menu.surface);
            s.app.call(w.role, "destroy", vec![]);
            s.app.call(w.xdg, "destroy", vec![]);
        }),
        ("a popup destroyed before the one in it", |s| {
            let w = s.open();
            let at = s.positioner(10, 10);
            let menu = s.popup(w.xdg, at);
            s.commit(menu.surface);
            let inner = s.popup(menu.xdg, at);
            s.commit(inner.surface);
            s.app.call(menu.role, "destroy", vec![]);
        }),
        ("a popup that is its own parent", |s| {
            let shell = s.app.global("xdg_wm_base");
            let surface = s.app.surface();
            let at = s.positioner(10, 10);
            let xdg = s.app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
            s.app.call(xdg, "get_popup", vec![A::O(xdg), A::O(at)]);
            s.commit(surface);
        }),
        ("popups that are each other's parent", |s| {
            let shell = s.app.global("xdg_wm_base");
            let at = s.positioner(10, 10);
            let (one, two) = (s.app.surface(), s.app.surface());
            let a = s.app.call(shell, "get_xdg_surface", vec![A::O(one)]);
            let b = s.app.call(shell, "get_xdg_surface", vec![A::O(two)]);
            s.app.call(a, "get_popup", vec![A::O(b), A::O(at)]);
            s.app.call(b, "get_popup", vec![A::O(a), A::O(at)]);
            s.commit(one);
            s.commit(two);
        }),
        ("a commit of a popup without a parent", |s| {
            let at = s.positioner(10, 10);
            let menu = s.popup(0, at);
            s.commit(menu.surface);
        }),
        ("a popup of a parent without a role", |s| {
            let shell = s.app.global("xdg_wm_base");
            let surface = s.app.surface();
            let parent = s.app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
            let at = s.positioner(10, 10);
            let menu = s.popup(parent, at);
            s.commit(menu.surface);
        }),
        ("a positioner with nothing set", |s| {
            let w = s.open();
            let shell = s.app.global("xdg_wm_base");
            let at = s.app.call(shell, "create_positioner", vec![]);
            let menu = s.popup(w.xdg, at);
            s.commit(menu.surface);
        }),
        ("a positioner without an anchor rectangle", |s| {
            let w = s.open();
            let shell = s.app.global("xdg_wm_base");
            let at = s.app.call(shell, "create_positioner", vec![]);
            s.app.call(at, "set_size", vec![A::I(10), A::I(10)]);
            let menu = s.popup(w.xdg, at);
            s.commit(menu.surface);
        }),
        ("reposition with a positioner with nothing set", |s| {
            let w = s.open();
            let at = s.positioner(10, 10);
            let menu = s.popup(w.xdg, at);
            s.commit(menu.surface);
            let shell = s.app.global("xdg_wm_base");
            let bad = s.app.call(shell, "create_positioner", vec![]);
            let args = vec![A::O(bad), A::U(1)];
            s.app.call(menu.role, "reposition", args);
        }),
        ("a positioner of width 0", |s| {
            s.positioner(0, 10);
        }),
        ("an anchor rectangle below 0", |s| {
            let at = s.positioner(10, 10);
            let rect = vec![A::I(0), A::I(0), A::I(-1), A::I(1)];
            s.app.call(at, "set_anchor_rect", rect);
        }),
        ("an anchor that nobody knows", |s| {
            let at = s.positioner(10, 10);
            s.app.call(at, "set_anchor", vec![A::U(99)]);
        }),
        ("a gravity that nobody knows", |s| {
            let at = s.positioner(10, 10);
            s.app.call(at, "set_gravity", vec![A::U(99)]);
        }),
        ("a parent size below 0", |s| {
            let at = s.positioner(10, 10);
            s.app.call(at, "set_parent_size", vec![A::I(-1), A::I(1)]);
        }),
        ("a grab after the popup is open", |s| {
            let w = s.open();
            let at = s.positioner(10, 10);
            let menu = s.popup(w.xdg, at);
            s.commit(menu.surface);
            let serial = s.serial(menu.xdg);
            s.ack(menu.xdg, serial);
            s.draw(menu.surface, 10, 10);
            let seat = s.app.global("wl_seat");
            s.app.call(menu.role, "grab", vec![A::O(seat), A::U(1)]);
        }),
        ("window geometry of size 0", |s| {
            let w = s.open();
            let rect = vec![A::I(0), A::I(0), A::I(0), A::I(10)];
            s.app.call(w.xdg, "set_window_geometry", rect);
        }),
        ("window geometry below 0", |s| {
            let w = s.open();
            let rect = vec![A::I(0), A::I(0), A::I(-5), A::I(10)];
            s.app.call(w.xdg, "set_window_geometry", rect);
        }),
        ("window geometry outside the surface", |s| {
            let w = s.open();
            let rect = vec![A::I(900), A::I(900), A::I(50), A::I(50)];
            s.app.call(w.xdg, "set_window_geometry", rect);
            s.commit(w.surface);
        }),
        ("window geometry without a role", |s| {
            let shell = s.app.global("xdg_wm_base");
            let surface = s.app.surface();
            let xdg = s.app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
            let rect = vec![A::I(0), A::I(0), A::I(5), A::I(5)];
            s.app.call(xdg, "set_window_geometry", rect);
        }),
        ("an ack without a role", |s| {
            let shell = s.app.global("xdg_wm_base");
            let surface = s.app.surface();
            let xdg = s.app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
            s.ack(xdg, 1);
        }),
        ("an ack of what was never sent", |s| {
            let w = s.open();
            s.ack(w.xdg, 0x7fff_0000);
        }),
        ("a min size below 0", |s| {
            let w = s.open();
            s.app.call(w.role, "set_min_size", vec![A::I(-1), A::I(0)]);
        }),
        ("a max size below 0", |s| {
            let w = s.open();
            s.app.call(w.role, "set_max_size", vec![A::I(0), A::I(-1)]);
        }),
        ("a min size above the max size", |s| {
            let w = s.open();
            s.app.call(w.role, "set_min_size", vec![A::I(50), A::I(50)]);
            s.app.call(w.role, "set_max_size", vec![A::I(20), A::I(20)]);
            s.commit(w.surface);
        }),
        ("a window that is its own parent", |s| {
            let w = s.open();
            s.app.call(w.role, "set_parent", vec![A::O(w.role)]);
        }),
        ("windows that are each other's parent", |s| {
            let (a, b) = (s.open(), s.open());
            s.app.call(a.role, "set_parent", vec![A::O(b.role)]);
            s.app.call(b.role, "set_parent", vec![A::O(a.role)]);
        }),
        ("resize at an edge that nobody knows", |s| {
            let w = s.open();
            let seat = s.app.global("wl_seat");
            let args = vec![A::O(seat), A::U(1), A::U(99)];
            s.app.call(w.role, "resize", args);
        }),
        ("a pong that nobody asked for", |s| {
            let shell = s.app.global("xdg_wm_base");
            s.app.call(shell, "pong", vec![A::U(9)]);
        }),
        ("two decorations for a window", |s| {
            let w = s.open();
            let bars = s.app.global("zxdg_decoration_manager_v1");
            for _ in 0..2 {
                let args = vec![A::O(w.role)];
                s.app.call(bars, "get_toplevel_decoration", args);
            }
        }),
        ("a title bar drawn by nobody", |s| {
            let w = s.open();
            let bars = s.app.global("zxdg_decoration_manager_v1");
            let args = vec![A::O(w.role)];
            let bar = s.app.call(bars, "get_toplevel_decoration", args);
            s.app.call(bar, "set_mode", vec![A::U(9)]);
        }),
        ("a window destroyed before its decoration", |s| {
            let w = s.open();
            let bars = s.app.global("zxdg_decoration_manager_v1");
            let args = vec![A::O(w.role)];
            let bar = s.app.call(bars, "get_toplevel_decoration", args);
            s.app.call(w.role, "destroy", vec![]);
            s.app.call(bar, "set_mode", vec![A::U(1)]);
            s.app.call(bar, "unset_mode", vec![]);
            s.app.call(bar, "destroy", vec![]);
        }),
        ("two dialogs for a window", |s| {
            let w = s.open();
            let dialogs = s.app.global("xdg_wm_dialog_v1");
            for _ in 0..2 {
                s.app.call(dialogs, "get_xdg_dialog", vec![A::O(w.role)]);
            }
        }),
        ("a window destroyed before its dialog", |s| {
            let w = s.open();
            let dialogs = s.app.global("xdg_wm_dialog_v1");
            let dialog = s.app.call(dialogs, "get_xdg_dialog", vec![A::O(w.role)]);
            s.app.call(w.role, "destroy", vec![]);
            s.app.call(dialog, "set_modal", vec![]);
            s.app.call(dialog, "destroy", vec![]);
        }),
        ("a layer that nobody knows", |s| {
            s.layer(9);
        }),
        ("another layer that nobody knows", |s| {
            let (_, panel) = s.layer(1);
            s.app.call(panel, "set_layer", vec![A::U(9)]);
        }),
        ("two layer surfaces for a surface", |s| {
            let (surface, _) = s.layer(1);
            let shell = s.app.global("zwlr_layer_shell_v1");
            let args = vec![A::O(surface), A::O(0), A::U(1), A::S("panel")];
            s.app.call(shell, "get_layer_surface", args);
        }),
        ("a layer surface for a window", |s| {
            let w = s.open();
            let shell = s.app.global("zwlr_layer_shell_v1");
            let args = vec![A::O(w.surface), A::O(0), A::U(1), A::S("panel")];
            s.app.call(shell, "get_layer_surface", args);
        }),
        ("a layer surface for a surface with a picture", |s| {
            let surface = s.app.surface();
            s.draw(surface, 10, 10);
            let shell = s.app.global("zwlr_layer_shell_v1");
            let args = vec![A::O(surface), A::O(0), A::U(1), A::S("panel")];
            s.app.call(shell, "get_layer_surface", args);
        }),
        ("a layer surface with no width and no anchors", |s| {
            let (surface, _) = s.layer(1);
            s.commit(surface);
        }),
        ("anchors that nobody knows", |s| {
            let (_, panel) = s.layer(1);
            s.app.call(panel, "set_anchor", vec![A::U(99)]);
        }),
        ("a keyboard wish that nobody knows", |s| {
            let (_, panel) = s.layer(1);
            let args = vec![A::U(99)];
            s.app.call(panel, "set_keyboard_interactivity", args);
        }),
        ("an ack that a layer surface was never sent", |s| {
            let (_, panel) = s.layer(1);
            s.ack(panel, 0x7fff_0000);
        }),
        ("a picture before a layer surface's first configure", |s| {
            let (surface, panel) = s.layer(1);
            s.app.call(panel, "set_size", vec![A::U(10), A::U(10)]);
            s.draw(surface, 10, 10);
        }),
        ("a layer surface's surface destroyed first", |s| {
            let (surface, panel) = s.layer(1);
            s.app.call(surface, "destroy", vec![]);
            s.app.call(panel, "set_size", vec![A::U(10), A::U(10)]);
            s.app.call(panel, "destroy", vec![]);
        }),
        ("a layer surface takes a popup that has a parent", |s| {
            let w = s.open();
            let (_, panel) = s.layer(1);
            let at = s.positioner(10, 10);
            let menu = s.popup(w.xdg, at);
            s.app.call(panel, "get_popup", vec![A::O(menu.role)]);
            s.commit(menu.surface);
        }),
    ];
    let comp = desk();
    let mut text = String::new();
    for (what, make) in all {
        let mut s = Script::new(&comp);
        make(&mut s);
        let end = disconnected(&mut s.app);
        writeln!(text, "{what}\n    {end}").unwrap();
    }
    compare("mistakes", &text);
}

impl Script {
    fn lock(&mut self) -> u32 {
        let manager = self.app.global("ext_session_lock_manager_v1");
        self.app.call(manager, "lock", vec![])
    }

    fn lock_surface_on(&mut self, lock: u32, surface: u32) -> u32 {
        let screen = self.app.global("wl_output");
        let args = vec![A::O(surface), A::O(screen)];
        self.app.call(lock, "get_lock_surface", args)
    }

    fn lock_surface(&mut self, lock: u32) -> (u32, u32) {
        let surface = self.app.surface();
        (surface, self.lock_surface_on(lock, surface))
    }

    /// A lock that holds, with its picture on the screen: the lock, the surface, and its role.
    fn locked(&mut self) -> (u32, u32, u32) {
        let lock = self.lock();
        let (surface, role) = self.lock_surface(lock);
        let serial = self.serial(role);
        self.ack(role, serial);
        self.draw(surface, 1280, 720);
        self.app.expect(lock, "locked");
        (lock, surface, role)
    }
}

#[test]
fn a_lock_from_first_to_last() {
    let comp = desk();
    let mut s = Script::new(&comp);
    let lock = s.lock();
    s.app.expect(lock, "locked");
    s.step("a lock");
    let (surface, role) = s.lock_surface(lock);
    let first = s.serial(role);
    s.step("a lock surface");
    s.ack(role, first);
    s.draw(surface, 1280, 720);
    s.step("ack, and the first picture");
    run(&comp, "output * scale 2");
    s.app.expect(role, "configure");
    let second = s.serial(role);
    s.step("scale 2");
    run(&comp, "output * scale 1");
    s.app.expect(role, "configure");
    s.step("scale 1, and nothing was acked");
    s.ack(role, second);
    s.draw(surface, 640, 360);
    s.step("ack and picture of scale 2");

    let mut other = Script::new(&comp);
    let refused = other.lock();
    other.step("another app locks");
    other.lock_surface(refused);
    other.step("and wants a lock surface");
    other.app.call(refused, "destroy", vec![]);
    other.step("and gives up");
    s.text += &other.text;

    let again = s.lock();
    s.step("the same app locks again");
    s.app.call(again, "destroy", vec![]);
    s.app.call(role, "destroy", vec![]);
    s.step("the lock surface is destroyed");
    let (_, role) = s.lock_surface(lock);
    s.step("another one");
    s.app.call(lock, "unlock_and_destroy", vec![]);
    s.step("unlocked");
    s.app.call(role, "destroy", vec![]);
    s.step("the lock surface is destroyed");
    s.compare("lock");
}

#[test]
fn what_each_mistake_of_a_lock_screen_ends_in() {
    type Mistake = fn(&mut Script);
    let all: &[(&str, Mistake)] = &[
        ("a lock destroyed while it holds", |s| {
            let (lock, ..) = s.locked();
            s.app.call(lock, "destroy", vec![]);
        }),
        ("an unlock with a lock that was turned down", |s| {
            s.locked();
            let second = s.lock();
            s.app.expect(second, "finished");
            s.app.call(second, "unlock_and_destroy", vec![]);
        }),
        ("two lock surfaces for a screen", |s| {
            let (lock, ..) = s.locked();
            s.lock_surface(lock);
        }),
        ("a lock surface for a window", |s| {
            let w = s.open();
            let lock = s.lock();
            s.lock_surface_on(lock, w.surface);
        }),
        ("a window for a lock surface", |s| {
            let (_, surface, _) = s.locked();
            let shell = s.app.global("xdg_wm_base");
            let args = vec![A::O(surface)];
            let xdg = s.app.call(shell, "get_xdg_surface", args);
            s.app.call(xdg, "get_toplevel", vec![]);
        }),
        ("a lock surface for a surface with a picture", |s| {
            let surface = s.app.surface();
            s.draw(surface, 10, 10);
            let lock = s.lock();
            s.lock_surface_on(lock, surface);
        }),
        ("a lock surface for a surface that gets a picture", |s| {
            let surface = s.app.surface();
            let buffer = s.app.buffer(10, 10, 0);
            let args = vec![A::O(buffer), A::I(0), A::I(0)];
            s.app.call(surface, "attach", args);
            let lock = s.lock();
            s.lock_surface_on(lock, surface);
        }),
        ("a commit before the first ack", |s| {
            let lock = s.lock();
            let (surface, _) = s.lock_surface(lock);
            s.commit(surface);
        }),
        ("a picture of another size", |s| {
            let (_, surface, _) = s.locked();
            s.draw(surface, 1280, 719);
        }),
        ("an empty picture", |s| {
            let (_, surface, _) = s.locked();
            s.empty(surface);
        }),
        ("a commit without a picture", |s| {
            let (_, surface, _) = s.locked();
            s.commit(surface);
        }),
        ("a picture of twice the size, at scale 2", |s| {
            let (_, surface, _) = s.locked();
            s.app.call(surface, "set_buffer_scale", vec![A::I(2)]);
            s.draw(surface, 2560, 1440);
        }),
        ("a turned picture", |s| {
            let (_, surface, _) = s.locked();
            s.app.call(surface, "set_buffer_transform", vec![A::I(1)]);
            s.draw(surface, 720, 1280);
        }),
        ("a small picture that is stretched", |s| {
            let (_, surface, _) = s.locked();
            let viewporter = s.app.global("wp_viewporter");
            let view = s.app.call(viewporter, "get_viewport", vec![A::O(surface)]);
            let size = vec![A::I(1280), A::I(720)];
            s.app.call(view, "set_destination", size);
            s.draw(surface, 10, 10);
        }),
        ("an ack that was never sent", |s| {
            let (.., role) = s.locked();
            s.ack(role, 0x7fff_0000);
        }),
        ("the same ack again", |s| {
            let lock = s.lock();
            let (_, role) = s.lock_surface(lock);
            let serial = s.serial(role);
            s.ack(role, serial);
            s.ack(role, serial);
        }),
        ("the surface destroyed first", |s| {
            let (_, surface, role) = s.locked();
            s.app.call(surface, "destroy", vec![]);
            s.ack(role, 1);
            s.app.call(role, "destroy", vec![]);
        }),
        ("an empty picture after the unlock", |s| {
            let (lock, surface, _) = s.locked();
            s.app.call(lock, "unlock_and_destroy", vec![]);
            s.empty(surface);
        }),
        ("a picture of another size after the unlock", |s| {
            let (lock, surface, _) = s.locked();
            s.app.call(lock, "unlock_and_destroy", vec![]);
            s.draw(surface, 10, 10);
        }),
        ("a commit for a lock that was turned down", |s| {
            s.locked();
            let second = s.lock();
            let surface = s.app.surface();
            let screen = s.app.globals["wl_output"][0];
            let screen = s.app.bind("wl_output", screen.0, screen.1);
            let args = vec![A::O(surface), A::O(screen)];
            s.app.call(second, "get_lock_surface", args);
            s.commit(surface);
        }),
        ("the manager destroyed first", |s| {
            let (lock, ..) = s.locked();
            let manager = s.app.global("ext_session_lock_manager_v1");
            s.app.call(manager, "destroy", vec![]);
            s.app.call(lock, "unlock_and_destroy", vec![]);
        }),
    ];
    let mut text = String::new();
    for (what, make) in all {
        // Each has a session of its own: some of them stay locked.
        let comp = desk();
        let mut s = Script::new(&comp);
        make(&mut s);
        let end = disconnected(&mut s.app);
        writeln!(text, "{what}\n    {end}").unwrap();
    }
    compare("lock_mistakes", &text);
}
