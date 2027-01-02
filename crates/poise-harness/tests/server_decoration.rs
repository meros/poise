//! Who draws the title bar of an app that asks as GTK does (`org_kde_kwin_server_decoration`), and what
//! a real GTK 3 and GTK 4 window make of it.
//!
//! The programs are `tests/clients/gtk-plain.c`, built twice; `POISE_GTK3_PLAIN` and `POISE_GTK4_PLAIN`
//! name them. Without them the tests with GTK only say that they did not run.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use poise_harness::hosted::HostedDesk;
use poise_harness::raw_client::{A, RawClient};
use poise_harness::wait;
use poise_ipc::IpcTreeNode;

const APP: u32 = 1;
const HOST: u32 = 2;

fn find(node: &IpcTreeNode, title: &str) -> Option<IpcTreeNode> {
    if node.name.as_deref() == Some(title) {
        return Some(node.clone());
    }
    let mut below = node.nodes.iter().chain(&node.floating_nodes);
    below.find_map(|n| find(n, title))
}

/// Whether Poise draws a title bar on the window, and its `border` in sway's words.
fn bar(desk: &HostedDesk, title: &str) -> (bool, String) {
    let mut window = None;
    wait::wait_for("the window", || {
        window = find(&desk.tree(), title);
        window.is_some()
    });
    let window = window.expect("the window");
    (window.deco_rect.height > 0, window.border)
}

/// A window whose app asks in `way` for `mode`, before its first commit.
fn open(app: &mut RawClient, title: &str, way: &str, mode: Option<u32>) -> u32 {
    let shell = app.global("xdg_wm_base");
    let surface = app.surface();
    let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
    let role = app.call(xdg, "get_toplevel", vec![]);
    app.call(role, "set_title", vec![A::S(title)]);
    let (manager, create, of, set) = if way == "kde" {
        let manager = "org_kde_kwin_server_decoration_manager";
        (manager, "create", surface, "request_mode")
    } else {
        let manager = "zxdg_decoration_manager_v1";
        (manager, "get_toplevel_decoration", role, "set_mode")
    };
    let manager = app.global(manager);
    let object = app.call(manager, create, vec![A::O(of)]);
    if let Some(mode) = mode {
        app.call(object, set, vec![A::U(mode)]);
    }
    app.call(surface, "commit", vec![]);
    app.expect(xdg, "configure");
    app.draw(surface, 200, 100, 0xff33_66aa);
    app.roundtrip();
    object
}

fn desk() -> HostedDesk {
    let desk = HostedDesk::start_with(&["--probation", "0"], &[]);
    let reply = desk.command("for_window [title=.] floating enable");
    assert!(reply.contains("true"), "{reply}");
    desk
}

/// The same wish has the same answer and the same bar, whichever protocol says it, also after a live
/// switch.
#[test]
fn both_protocols_get_the_same_bar() {
    let desk = desk();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let manager = app.global("org_kde_kwin_server_decoration_manager");
    let default = app.expect(manager, "default_mode");
    assert_eq!(default.word(0), HOST);
    let wishes = [
        ("open", None, HOST),
        ("own", Some(APP), APP),
        ("host", Some(HOST), HOST),
    ];
    let mut objects = Vec::new();
    for (name, mode, answer) in wishes {
        let kde = open(&mut app, &format!("kde {name}"), "kde", mode);
        let xdg = open(&mut app, &format!("xdg {name}"), "xdg", mode);
        objects.push((name, answer, kde, xdg));
    }
    for round in 0..3 {
        for (name, answer, kde, xdg) in &objects {
            let last = |object, event| app.of(object, event).last().map(|e| e.word(0));
            assert_eq!(last(*kde, "mode"), Some(*answer), "{name}, {round}");
            assert_eq!(last(*xdg, "configure"), Some(*answer), "{name}, {round}");
            let expected = (
                *answer == HOST,
                if *answer == HOST { "normal" } else { "csd" },
            );
            for way in ["kde", "xdg"] {
                let (drawn, border) = bar(&desk, &format!("{way} {name}"));
                assert_eq!((drawn, &*border), expected, "{way} {name}, {round}");
            }
        }
        desk.kill_and_wait();
        app.roundtrip();
    }
    // It still can change its mind.
    let (.., kde, _) = objects[0];
    app.call(kde, "request_mode", vec![A::U(APP)]);
    app.roundtrip();
    assert_eq!(bar(&desk, "kde open"), (false, "csd".to_owned()));
}

struct Plain {
    child: Child,
    /// How high the window and its content are, and how often it said so.
    says: Arc<Mutex<(usize, String)>>,
}

impl Plain {
    fn start(desk: &HostedDesk, version: u32, args: &[&str]) -> Option<Self> {
        let name = format!("POISE_GTK{version}_PLAIN");
        let Some(program) = std::env::var_os(&name) else {
            eprintln!("NOT RUN: {name} does not name the GTK program");
            return None;
        };
        let mut child = Command::new(program)
            .args(args)
            .env("XDG_RUNTIME_DIR", desk.dir())
            .env("HOME", desk.dir())
            .env("WAYLAND_DISPLAY", &desk.wayland_socket)
            .env("GDK_BACKEND", "wayland")
            .env("GSK_RENDERER", "cairo")
            .env("GTK_A11Y", "none")
            .env("NO_AT_BRIDGE", "1")
            .env("GSETTINGS_BACKEND", "memory")
            .env_remove("GTK_CSD")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the GTK program");
        let out = child.stdout.take().expect("stdout");
        let says = Arc::new(Mutex::new((0, String::new())));
        let heard = says.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let mut says = heard.lock().unwrap();
                *says = (says.0 + 1, line);
            }
        });
        Some(Self { child, says })
    }

    /// How much higher the window is than what is in it, once the app has drawn and gone on a while.
    fn above_content(&mut self) -> i32 {
        let from = self.says.lock().unwrap().0;
        let mut above = None;
        wait::wait_for("the GTK window", || {
            let ended = self.child.try_wait().expect("wait");
            assert!(ended.is_none(), "it ended: {ended:?}");
            let (count, line) = self.says.lock().unwrap().clone();
            let mut sizes = line.split(' ').filter_map(|n| n.parse::<i32>().ok());
            above = match (sizes.next(), sizes.next()) {
                (Some(window), Some(content)) if content > 1 => Some(window - content),
                _ => None,
            };
            count >= from + 3 && above.is_some()
        });
        above.expect("sizes")
    }
}

impl Drop for Plain {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn gtk_draws_no_bar(version: u32) {
    let desk = desk();
    let Some(mut app) = Plain::start(&desk, version, &[]) else {
        return;
    };
    for round in 0..3 {
        assert_eq!(app.above_content(), 0, "GTK draws a title bar, {round}");
        assert!(bar(&desk, "plain").0, "Poise draws none, {round}");
        desk.kill_and_wait();
    }
    // One that opens after a switch.
    drop(app);
    let mut app = Plain::start(&desk, version, &[]).expect("the program");
    assert_eq!(app.above_content(), 0);
    drop(app);

    // An app with a header bar keeps it, and has no second one.
    let mut app = Plain::start(&desk, version, &["own"]).expect("the program");
    for _ in 0..2 {
        assert!(app.above_content() > 20, "the header bar");
        assert!(!bar(&desk, "plain").0, "two title bars");
        desk.kill_and_wait();
    }
}

#[test]
fn a_plain_gtk_3_window_has_one_title_bar() {
    gtk_draws_no_bar(3);
}

#[test]
fn a_plain_gtk_4_window_has_one_title_bar() {
    gtk_draws_no_bar(4);
}
