//! Apps that say one thing at a time, and the list of what they are told of windows and menus. Nothing in
//! here knows the compositor, so each that has the protocols can be compared with the lists:
//! `shell_messages.rs` does it with Poise, and `poise-tiny` with itself.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use fussy::client::{A, Event, RawClient, Window};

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
pub struct Script {
    pub app: RawClient,
    pub text: String,
}

impl Script {
    pub fn new(mut app: RawClient) -> Self {
        // Who wants to ack does so by hand.
        app.polite = false;
        Self {
            app,
            text: String::new(),
        }
    }

    /// `what` was done: note it, and what came of it.
    pub fn step(&mut self, what: &str) {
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
    pub fn serial(&mut self, xdg: u32) -> u32 {
        self.app.roundtrip();
        let last = self.app.of(xdg, "configure").last();
        last.expect("a configure").word(0)
    }

    pub fn ack(&mut self, object: u32, serial: u32) {
        self.app.call(object, "ack_configure", vec![A::U(serial)]);
    }

    pub fn commit(&mut self, surface: u32) {
        self.app.call(surface, "commit", vec![]);
    }

    pub fn empty(&mut self, surface: u32) {
        let nothing = vec![A::O(0), A::I(0), A::I(0)];
        self.app.call(surface, "attach", nothing);
        self.commit(surface);
    }

    pub fn draw(&mut self, surface: u32, w: i32, h: i32) {
        self.app.draw(surface, w, h, 0xff33_66aa);
    }

    pub fn compare(&self, list: &str) {
        compare(list, &self.text);
    }
}

/// The list `list` as it is written down.
pub fn told(list: &str) -> String {
    std::fs::read_to_string(path(list)).unwrap_or_default()
}

pub fn path(list: &str) -> PathBuf {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../poise-harness/tests/told");
    Path::new(folder).join(format!("{list}.txt"))
}

#[track_caller]
pub fn compare(list: &str, text: &str) {
    if std::env::var_os("POISE_UPDATE_GOLDENS").is_some() {
        std::fs::write(path(list), text).unwrap();
        return;
    }
    let want = told(list);
    for (n, (want, got)) in want.lines().zip(text.lines()).enumerate() {
        assert_eq!(got, want, "line {} of told/{list}.txt\n\n{text}", n + 1);
    }
    assert_eq!(
        text.lines().count(),
        want.lines().count(),
        "told/{list}.txt\n\n{text}"
    );
}

pub fn toplevel(app: &mut RawClient) -> Window {
    let shell = app.global("xdg_wm_base");
    let surface = app.surface();
    let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
    let role = app.call(xdg, "get_toplevel", vec![]);
    Window { surface, xdg, role }
}

impl Script {
    /// An open window that fills the screen, of which nothing is noted.
    pub fn open(&mut self) -> Window {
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

    pub fn positioner(&mut self, w: i32, h: i32) -> u32 {
        let app = &mut self.app;
        let shell = app.global("xdg_wm_base");
        let positioner = app.call(shell, "create_positioner", vec![]);
        app.call(positioner, "set_size", vec![A::I(w), A::I(h)]);
        let rect = vec![A::I(10), A::I(20), A::I(30), A::I(40)];
        app.call(positioner, "set_anchor_rect", rect);
        positioner
    }

    pub fn popup(&mut self, parent: u32, positioner: u32) -> Window {
        let app = &mut self.app;
        let shell = app.global("xdg_wm_base");
        let surface = app.surface();
        let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let role = app.call(xdg, "get_popup", vec![A::O(parent), A::O(positioner)]);
        Window { surface, xdg, role }
    }

    pub fn layer(&mut self, layer: u32) -> (u32, u32) {
        let app = &mut self.app;
        let shell = app.global("zwlr_layer_shell_v1");
        let surface = app.surface();
        let args = vec![A::O(surface), A::O(0), A::U(layer), A::S("panel")];
        (surface, app.call(shell, "get_layer_surface", args))
    }
}

/// Why the server ends `app`, which it has to. Poise's words are left out: they are for people.
#[track_caller]
pub fn disconnected(app: &mut RawClient) -> String {
    if app.try_roundtrip() {
        return "goes on".into();
    }
    let told = app.error.as_deref().unwrap_or("no reason");
    let code = told.split(':').next().unwrap();
    code.into()
}

/// Whether a mistake of the list is one with a panel.
pub fn with_a_panel(mistake: &str) -> bool {
    let without_its_name = [
        "anchors that nobody knows",
        "a keyboard wish that nobody knows",
    ];
    mistake.contains("layer") || without_its_name.contains(&mistake)
}

/// Every mistake with these protocols that can be made, and whether it ends the app.
///
/// A mistake with a panel is left out where there are none.
pub fn mistakes(connect: &dyn Fn() -> RawClient) -> String {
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
    let panels = connect().globals.contains_key("zwlr_layer_shell_v1");
    let mut text = String::new();
    for (what, make) in all {
        if !panels && with_a_panel(what) {
            continue;
        }
        let mut s = Script::new(connect());
        make(&mut s);
        let end = disconnected(&mut s.app);
        writeln!(text, "{what}\n    {end}").unwrap();
    }
    text
}

/// What an app is told of a menu that hangs from a window in the corner of the screen.
pub fn menu(app: RawClient) -> String {
    let mut s = Script::new(app);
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
    s.text
}
