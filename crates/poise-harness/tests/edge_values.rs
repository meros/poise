//! Requests with values at the edge of what fits, and with objects that make no sense there: the app
//! may be disconnected, but Poise and every other app go on.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use poise_harness::HeadlessCompositor;
use poise_harness::common::run;
use poise_harness::raw_client::{A, RawClient, Window};
use poise_host::table::{ArgType, Interface, Message};

/// Another app, with a window, that must not notice anything.
struct Other(RawClient, Window);

impl Other {
    fn new(comp: &HeadlessCompositor) -> Self {
        let mut app = RawClient::connect(&comp.wayland_socket);
        let w = app.window("other");
        Self(app, w)
    }

    fn goes_on(&mut self) {
        self.0.draw(self.1.surface, 50, 50, 0xffff_ffff);
        self.0.roundtrip();
    }
}

fn pool(app: &mut RawClient, size: i32) -> u32 {
    let file = tempfile::tempfile().expect("shm file");
    file.set_len(size as u64).expect("shm size");
    let shm = app.global("wl_shm");
    app.call(shm, "create_pool", vec![A::Fd(file.into()), A::I(size)])
}

fn subsurface(app: &mut RawClient, parent: u32) -> (u32, u32) {
    let manager = app.global("wl_subcompositor");
    let child = app.surface();
    let args = vec![A::O(child), A::O(parent)];
    let role = app.call(manager, "get_subsurface", args);
    (child, role)
}

#[test]
fn a_pool_without_a_size_ends_only_its_app() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut other = Other::new(&comp);
    for size in [0, -1, i32::MIN] {
        let mut app = RawClient::connect(&comp.wayland_socket);
        let pool = pool(&mut app, 256);
        app.call(pool, "resize", vec![A::I(size)]);
        assert!(!app.try_roundtrip(), "{size} is taken");
        other.goes_on();
        // wl_shm.error.invalid_fd
        let error = app.error.expect("a protocol error");
        assert!(error.starts_with("wl_shm_pool error 2:"), "{error}");
    }
}

#[test]
fn a_subsurface_beside_itself_ends_only_its_app() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut other = Other::new(&comp);
    for request in ["place_above", "place_below"] {
        // The lowest and the topmost child.
        for topmost in [true, false] {
            let mut app = RawClient::connect(&comp.wayland_socket);
            let w = app.window("app");
            let children = [(); 2].map(|()| subsurface(&mut app, w.surface));
            let (child, role) = children[usize::from(topmost)];
            app.call(role, request, vec![A::O(child)]);
            assert!(!app.try_roundtrip(), "{request} itself is taken");
            other.goes_on();
            // wl_subsurface.error.bad_surface
            let error = app.error.expect("a protocol error");
            assert!(error.starts_with("wl_subsurface error 0:"), "{error}");
        }
    }
}

/// The place of a menu is a sum of what its app says.
#[test]
fn a_menu_at_the_edge_of_the_numbers_ends_nothing() {
    const MAX: i32 = i32::MAX;
    const MIN: i32 = i32::MIN;
    let comp = HeadlessCompositor::start(1280, 720);
    let mut other = Other::new(&comp);
    // The size, the place and size of the anchor, and the offset, the same both ways.
    for (size, at, anchor, offset) in [
        (MAX, 0, 1, MAX),
        (MAX, MIN, MAX, MIN),
        (10, 0, 1, MIN),
        (10, MAX, 1, 0),
        (10, MAX, MAX, MAX),
    ] {
        // In the middle, and at the corners top left and bottom right.
        for edge in [0, 5, 8] {
            let mut app = RawClient::connect(&comp.wayland_socket);
            let w = app.window("app");
            let shell = app.global("xdg_wm_base");
            let positioner = app.call(shell, "create_positioner", vec![]);
            app.call(positioner, "set_size", vec![A::I(size), A::I(size)]);
            let rect = [at, at, anchor, anchor].map(A::I);
            app.call(positioner, "set_anchor_rect", rect.into());
            app.call(positioner, "set_offset", vec![A::I(offset), A::I(offset)]);
            app.call(positioner, "set_anchor", vec![A::U(edge)]);
            app.call(positioner, "set_gravity", vec![A::U(edge)]);
            // Every way to make it fit.
            app.call(positioner, "set_constraint_adjustment", vec![A::U(63)]);
            let surface = app.surface();
            let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
            app.call(xdg, "get_popup", vec![A::O(w.xdg), A::O(positioner)]);
            app.call(surface, "commit", vec![]);
            assert!(app.try_roundtrip(), "{:?}", app.error);
            other.goes_on();
        }
    }
}

/// A menu may open at a point. Only an anchor below zero is an error, and a menu without a size.
#[test]
fn only_a_menu_with_a_wrong_size_ends_its_app() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut other = Other::new(&comp);
    for (request, w, h, taken) in [
        ("set_anchor_rect", 0, 0, true),
        ("set_anchor_rect", 0, 1, true),
        ("set_anchor_rect", 1, 0, true),
        ("set_anchor_rect", -1, 1, false),
        ("set_anchor_rect", 1, i32::MIN, false),
        ("set_size", 0, 1, false),
        ("set_size", 1, 0, false),
        ("set_size", 1, -1, false),
    ] {
        let mut app = RawClient::connect(&comp.wayland_socket);
        let shell = app.global("xdg_wm_base");
        let positioner = app.call(shell, "create_positioner", vec![]);
        let mut args = vec![A::I(w), A::I(h)];
        if request == "set_anchor_rect" {
            args.splice(0..0, [A::I(0), A::I(0)]);
        }
        app.call(positioner, request, args);
        let alive = app.try_roundtrip();
        assert_eq!(alive, taken, "{request} {w} {h}: {:?}", app.error);
        other.goes_on();
        if !taken {
            // xdg_positioner.error.invalid_input
            let error = app.error.expect("a protocol error");
            assert!(error.starts_with("xdg_positioner error 0:"), "{error}");
        }
    }
}

type Live = BTreeMap<u32, (Rc<Interface>, u32)>;

/// A file that is shorter than the app says: reading it as mapped memory would end Poise.
#[test]
fn a_keymap_longer_than_its_file_ends_nothing() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut other = Other::new(&comp);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let seat = app.global("wl_seat");
    let manager = app.global("zwp_virtual_keyboard_manager_v1");
    for (len, size) in [(0, 0), (0, 4096), (10, 100_000), (10, u32::MAX)] {
        let keyboard = app.call(manager, "create_virtual_keyboard", vec![A::O(seat)]);
        let file = tempfile::tempfile().expect("keymap file");
        file.set_len(len).expect("size");
        let args = vec![A::U(1), A::Fd(file.into()), A::U(size)];
        app.call(keyboard, "keymap", args);
        app.roundtrip();
        other.goes_on();
    }
}

/// The planes of a picture on the graphics card may come in any order, but none may be missing.
#[test]
fn a_picture_without_its_first_plane_ends_only_its_app() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut other = Other::new(&comp);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let dmabuf = app.global("zwp_linux_dmabuf_v1");
    let params = app.call(dmabuf, "create_params", vec![]);
    let file = tempfile::tempfile().expect("file");
    file.set_len(4096).expect("size");
    let (plane, offset, stride) = (1, 0, 64);
    let args = [plane, offset, stride, 0, 0].map(A::U);
    let args = std::iter::once(A::Fd(file.into())).chain(args);
    app.call(params, "add", args.collect());
    // XRGB8888
    let args = vec![A::I(16), A::I(16), A::U(0x3432_5258), A::U(0)];
    app.call(params, "create", args);
    assert!(!app.try_roundtrip(), "a picture without plane 0 is taken");
    other.goes_on();
    // zwp_linux_buffer_params_v1.error.incomplete
    let error = app.error.expect("a protocol error");
    assert!(
        error.starts_with("zwp_linux_buffer_params_v1 error 3:"),
        "{error}"
    );
}

/// An app may ask about a screen before it has heard that it is gone.
#[test]
fn a_screen_that_is_gone_may_still_be_named() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut other = Other::new(&comp);
    run(&comp, "poise_add_virtual_output DP-1 1920 1080");
    let mut app = RawClient::connect(&comp.wayland_socket);
    let manager = app.global("zxdg_output_manager_v1");
    let screens = app.globals["wl_output"].clone();
    assert_eq!(screens.len(), 2);
    let screens = screens.into_iter();
    let screens: Vec<u32> = screens.map(|(n, v)| app.bind("wl_output", n, v)).collect();
    app.roundtrip();
    run(&comp, "poise_remove_virtual_output DP-1");
    for screen in screens {
        app.call(manager, "get_xdg_output", vec![A::O(screen)]);
        let alive = app.try_roundtrip();
        other.goes_on();
        assert!(alive, "{:?}", app.error);
    }
}

const EDGES: [i32; 5] = [0, -1, 1, i32::MIN, i32::MAX];

/// An app with an object of most kinds that apps use.
struct App {
    client: RawClient,
    surfaces: Vec<u32>,
    /// A surface that was destroyed.
    dead: u32,
}

impl App {
    fn new(comp: &HeadlessCompositor) -> Self {
        let mut c = RawClient::connect(&comp.wayland_socket);
        c.strict = false;
        let w = c.window("edge");
        let (child, _) = subsurface(&mut c, w.surface);
        let (sibling, _) = subsurface(&mut c, w.surface);
        c.draw(child, 10, 10, 0xff00_ff00);
        let popup = c.popup(w.xdg);
        pool(&mut c, 4096);
        c.buffer(8, 8, 0xff00_00ff);
        let layer = c.surface();
        let shell = c.global("zwlr_layer_shell_v1");
        let args = vec![A::O(layer), A::O(0), A::U(2), A::S("edge")];
        c.call(shell, "get_layer_surface", args);
        let seat = c.global("wl_seat");
        let mut pointer = 0;
        for device in ["get_keyboard", "get_touch", "get_pointer"] {
            pointer = c.call(seat, device, vec![]);
        }
        // What makes an object of its own from one other object, or from none.
        for (global, request, on) in [
            ("wl_compositor", "create_region", None),
            ("wl_data_device_manager", "create_data_source", None),
            ("wl_data_device_manager", "get_data_device", Some(seat)),
            (
                "zwp_primary_selection_device_manager_v1",
                "create_source",
                None,
            ),
            (
                "zwp_primary_selection_device_manager_v1",
                "get_device",
                Some(seat),
            ),
            ("zwlr_data_control_manager_v1", "create_data_source", None),
            (
                "zwlr_data_control_manager_v1",
                "get_data_device",
                Some(seat),
            ),
            ("xdg_wm_base", "create_positioner", None),
            (
                "zxdg_decoration_manager_v1",
                "get_toplevel_decoration",
                Some(w.role),
            ),
            ("xdg_activation_v1", "get_activation_token", None),
            ("wp_viewporter", "get_viewport", Some(w.surface)),
            (
                "wp_fractional_scale_manager_v1",
                "get_fractional_scale",
                Some(w.surface),
            ),
            ("zwp_linux_dmabuf_v1", "create_params", None),
            ("zwp_text_input_manager_v3", "get_text_input", Some(seat)),
            (
                "zwp_input_method_manager_v2",
                "get_input_method",
                Some(seat),
            ),
            ("zwp_tablet_manager_v2", "get_tablet_seat", Some(seat)),
            ("wp_cursor_shape_manager_v1", "get_pointer", Some(pointer)),
            (
                "zwp_relative_pointer_manager_v1",
                "get_relative_pointer",
                Some(pointer),
            ),
            (
                "ext_background_effect_manager_v1",
                "get_background_effect",
                Some(w.surface),
            ),
            (
                "wp_color_representation_manager_v1",
                "get_surface",
                Some(w.surface),
            ),
            ("wp_color_manager_v1", "get_surface", Some(w.surface)),
            ("wp_color_manager_v1", "create_parametric_creator", None),
            (
                "zwp_virtual_keyboard_manager_v1",
                "create_virtual_keyboard",
                Some(seat),
            ),
            (
                "zwlr_virtual_pointer_manager_v1",
                "create_virtual_pointer",
                Some(seat),
            ),
            ("zwlr_output_manager_v1", "create_configuration", None),
        ] {
            if !c.globals.contains_key(global) {
                continue;
            }
            let id = c.global(global);
            let live = c.live();
            let knows = |m: &&Message| m.name == request && m.since <= live[&id].1;
            let Some(m) = live[&id].0.requests.iter().find(knows) else {
                continue;
            };
            let args = m.args.iter().filter(|a| **a != ArgType::NewId);
            let args = args.map(|a| match a {
                ArgType::Word => A::U(1),
                _ => A::O(on.expect("an object")),
            });
            c.call(id, request, args.collect());
        }
        let output = c.global("wl_output");
        let screencopy = c.global("zwlr_screencopy_manager_v1");
        let args = vec![A::I(0), A::O(output)];
        c.call(screencopy, "capture_output", args);
        let sources = c.global("ext_output_image_capture_source_manager_v1");
        let source = c.call(sources, "create_source", vec![A::O(output)]);
        let copies = c.global("ext_image_copy_capture_manager_v1");
        let args = vec![A::O(source), A::U(0)];
        let session = c.call(copies, "create_session", args);
        c.call(session, "create_frame", vec![]);
        let constraints = c.global("zwp_pointer_constraints_v1");
        let args = vec![A::O(w.surface), A::O(pointer), A::O(0), A::U(2)];
        c.call(constraints, "lock_pointer", args);
        let idle = c.global("ext_idle_notifier_v1");
        let args = vec![A::U(1000), A::O(seat)];
        c.call(idle, "get_idle_notification", args);
        for global in c.globals.clone().into_keys() {
            c.global(&global);
        }
        let dead = c.surface();
        c.call(dead, "destroy", vec![]);
        c.roundtrip();
        Self {
            client: c,
            surfaces: vec![w.surface, child, sibling, popup.surface, layer],
            dead,
        }
    }

    /// Make Poise use what it was told.
    fn commit(&mut self) -> bool {
        for surface in self.surfaces.clone().into_iter().rev() {
            if self.client.live().contains_key(&surface) {
                self.client.call(surface, "commit", vec![]);
            }
        }
        self.client.try_roundtrip()
    }
}

/// What fills the arguments of one request.
#[derive(Debug, Clone)]
struct Case {
    interface: String,
    request: String,
    /// Which object of that interface.
    which: usize,
    words: Vec<i32>,
    object: Object,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Object {
    None,
    Dead,
    /// For each argument the object of its kind with this number: one of them is itself.
    Number(usize),
}

/// The kinds of the objects that each request takes.
type Kinds = BTreeMap<(String, String), Vec<String>>;

fn kinds() -> Kinds {
    let mut kinds = Kinds::new();
    let mut seen = BTreeSet::new();
    let mut todo = poise_backend::protocols::tables::globals();
    while let Some(i) = todo.pop() {
        if !seen.insert(i.name) {
            continue;
        }
        for m in i.requests {
            let names = m.arg_interfaces.iter().map(|i| i.name.to_owned()).collect();
            kinds.insert((i.name.to_owned(), m.name.to_owned()), names);
        }
        for m in i.requests.iter().chain(i.events) {
            todo.extend(m.child_interface);
        }
    }
    kinds
}

fn cases(live: &Live, kinds: &Kinds) -> Vec<Case> {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    let mut cases = Vec::new();
    for (iface, version) in live.values() {
        let n = seen.entry(&iface.name).or_default();
        let which = *n;
        *n += 1;
        // Another surface has another role; of the rest one is enough.
        if which > 0 && iface.name != "wl_subsurface" && iface.name != "wl_surface" {
            continue;
        }
        for m in iface.requests.iter().filter(|m| m.since <= *version) {
            let words = m.args.iter().filter(|a| **a == ArgType::Word).count();
            let takes = kinds.get(&(iface.name.clone(), m.name.clone()));
            let there = |kind: &String| live.values().filter(|(i, _)| i.name == *kind).count();
            let numbers = takes.into_iter().flatten().map(there).max();
            let mut objects = vec![Object::None];
            if let Some(numbers) = numbers {
                objects.push(Object::Dead);
                objects.extend((0..numbers).map(Object::Number));
            }
            let mut fills = vec![vec![1; words]];
            for edge in EDGES.into_iter().filter(|_| words > 0) {
                fills.push(vec![edge; words]);
                for i in (0..words).filter(|_| words > 1) {
                    let mut one = vec![1; words];
                    one[i] = edge;
                    fills.push(one);
                }
            }
            for object in &objects {
                for words in &fills {
                    cases.push(Case {
                        interface: iface.name.clone(),
                        request: m.name.clone(),
                        which,
                        words: words.clone(),
                        object: *object,
                    });
                }
            }
        }
    }
    cases
}

/// Send the request. `false` when the app is disconnected.
fn send(app: &mut App, case: &Case, kinds: &Kinds) -> bool {
    let live = app.client.live();
    let of = |name: &str| {
        let ids = live.iter().filter(|(_, (i, _))| i.name == name);
        ids.map(|(id, _)| *id).collect::<Vec<_>>()
    };
    let Some(id) = of(&case.interface).get(case.which).copied() else {
        return false;
    };
    let iface = live[&id].0.clone();
    let op = iface.request(&case.request).expect("request");
    let msg = &iface.requests[usize::from(op)];
    let takes = &kinds[&(case.interface.clone(), case.request.clone())];
    // Once more, for what may be asked only once.
    for _ in 0..if msg.destructor { 1 } else { 2 } {
        let mut takes = takes.iter();
        let mut words = case.words.iter();
        let args = msg
            .args
            .iter()
            .filter(|a| **a != ArgType::NewId)
            .map(|a| match a {
                ArgType::Word => A::I(*words.next().expect("word")),
                ArgType::Str => A::S("edge"),
                ArgType::Array => A::Bytes(vec![0xff; 4]),
                ArgType::Fd => {
                    let file = tempfile::tempfile().expect("file");
                    file.set_len(4096).expect("size");
                    A::Fd(file.into())
                }
                _ => {
                    let ids = of(takes.next().expect("the kind of an object"));
                    A::O(match case.object {
                        Object::Dead => app.dead,
                        Object::Number(n) if !ids.is_empty() => ids[n % ids.len()],
                        _ => 0,
                    })
                }
            });
        let args: Vec<_> = args.collect();
        app.client.call(id, &case.request, args);
    }
    app.commit()
}

/// Every request of every object that [`App`] has, with each value; one of `PARTS` parts of them, so
/// that the parts run beside each other.
fn sweep(part: usize) {
    let mut comp = HeadlessCompositor::start(1280, 720);
    let mut other = Other::new(&comp);
    let mut app = App::new(&comp);
    let kinds = kinds();
    let mut all = cases(&app.client.live(), &kinds);
    // The library answers those of `wl_display` and `wl_registry`.
    all.retain(|c| !matches!(&*c.interface, "wl_display" | "wl_registry"));
    assert!(all.len() > 2000, "only {} requests", all.len());
    let mut deadly = Vec::new();
    for case in all.iter().skip(part).step_by(PARTS) {
        let again = !send(&mut app, case, &kinds) || case.object != Object::None;
        let ended = !other.0.try_roundtrip();
        if ended {
            println!("this ended the session: {case:?}");
            deadly.push(case);
            comp = HeadlessCompositor::start(1280, 720);
            other = Other::new(&comp);
        }
        if ended || again {
            app = App::new(&comp);
        }
    }
    assert!(deadly.is_empty(), "these ended the session: {deadly:#?}");
}

const PARTS: usize = 4;

#[test]
fn no_edge_value_ends_the_session_1() {
    sweep(0);
}

#[test]
fn no_edge_value_ends_the_session_2() {
    sweep(1);
}

#[test]
fn no_edge_value_ends_the_session_3() {
    sweep(2);
}

#[test]
fn no_edge_value_ends_the_session_4() {
    sweep(3);
}
