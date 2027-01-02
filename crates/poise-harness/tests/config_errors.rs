//! An error in the config: a box on the screen that says what is wrong, the settings that stay in
//! force, what `reload` answers, and the `poise_config` event for panels.

use std::path::PathBuf;

use poise_config::PoiseConfig;
use poise_harness::{HeadlessCompositor, RecordedPointerEvent, WaylandTestClient};
use poise_ipc::IpcClient;
use poise_render::RgbaFrame;
use serde_json::Value;

const W: u32 = 1000;
const H: u32 = 600;
/// A point on the box, which is at the top and in the middle.
const ON_BOX: (u32, u32) = (500, 24);

const GOOD: &str = "xwayland disable\ngaps inner 10\npoise_edge tone dark\n";
/// Lines of sway's without an effect here, too.
const BAD: &str = "xwayland disable\ngaps inner 30\npoise_edge tone dark\ntiling_drag disable\n\
                   bogus_word 1\nbindsym Mod4+nokey kill\nmode \"resize\" {\nbindsym x kill\n}\n";

struct Desk {
    comp: HeadlessCompositor,
    path: PathBuf,
    _dir: tempfile::TempDir,
}

impl Desk {
    /// As `poise --config <name>` starts.
    fn new(name: &str, text: &str) -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join(name);
        std::fs::write(&path, text).expect("write");
        let config = PoiseConfig::load_file(&path)
            .unwrap_or_else(|err| PoiseConfig::unreadable(Some(&path), &err));
        let comp = HeadlessCompositor::start_with_gles_from_file(W, H, config, path.clone());
        comp.tick_ms(1000.0);
        Self {
            comp,
            path,
            _dir: dir,
        }
    }

    fn write(&self, text: &str) {
        std::fs::write(&self.path, text).expect("write");
    }

    fn run(&self, command: &str) -> Vec<Value> {
        let reply = self.comp.run_command(command);
        serde_json::from_str(&reply).unwrap_or_else(|_| panic!("{command}: {reply}"))
    }

    /// Run `command`, which fails, and what it says.
    fn fails(&self, command: &str) -> String {
        let reply = self.run(command);
        assert_eq!(reply[0]["success"], false, "{command}: {reply:?}");
        reply[0]["error"].as_str().expect("a reason").to_string()
    }

    fn succeeds(&self, command: &str) {
        let reply = self.run(command);
        assert!(reply.iter().all(|r| r["success"] == true), "{reply:?}");
    }

    fn picture(&self) -> RgbaFrame {
        self.comp.tick_ms(500.0);
        self.comp.capture()
    }

    /// Whether the box is there, on an empty desktop: its paper is warm, the wallpaper blue.
    fn shows_box(&self) -> bool {
        let [red, _, blue, _] = self.picture().pixel(ON_BOX.0, 14);
        red >= blue
    }

    fn subscribe(&self) -> IpcClient {
        let mut events = self.comp.ipc();
        let reply = events.subscribe(&["poise_config"]).expect("subscribe");
        assert!(reply.contains("true"), "{reply}");
        events
    }
}

fn next(events: &mut IpcClient) -> Value {
    let event = events.next_event().expect("an event");
    serde_json::from_slice(&event.payload).expect("JSON")
}

/// Presses and releases that `app` was told of.
fn clicks(app: &WaylandTestClient) -> usize {
    let events = app.state.pointer_events.iter();
    events
        .filter(|e| matches!(e, RecordedPointerEvent::Button { .. }))
        .count()
}

fn lines(problems: &Value) -> Vec<u64> {
    let problems = problems.as_array().expect("a list").iter();
    problems
        .map(|p| p["line"].as_u64().expect("a line"))
        .collect()
}

#[test]
fn an_error_at_the_start_is_on_the_screen_and_a_right_file_takes_it_away() {
    let desk = Desk::new("config", BAD);
    assert!(desk.shows_box());
    desk.succeeds("mode resize; mode default");

    // Still wrong: the box stays, and `reload` says so.
    let said = desk.fails("reload");
    assert!(!said.contains("keeping"), "{said}");
    assert!(said.contains("config:5: bogus_word: no setting"), "{said}");
    assert!(said.contains("config:6: bindsym: "), "{said}");
    assert!(
        !said.contains("tiling_drag"),
        "a warning is no reason: {said}"
    );
    assert!(desk.shows_box());

    desk.write(GOOD);
    desk.succeeds("reload");
    assert!(!desk.shows_box());
}

#[test]
fn a_reload_with_an_error_changes_nothing() {
    let desk = Desk::new("config", GOOD);
    assert!(!desk.shows_box());
    let mut app = WaylandTestClient::connect(&desk.comp.wayland_socket);
    app.open_toplevel("app", "app");
    app.commit_solid_shm_buffer(0xFF20_4080);
    let size = app.state.last_configure_size.expect("a size");

    desk.write(BAD);
    desk.fails("reload");
    assert!(desk.shows_box());
    assert_eq!(app.state.last_configure_size, Some(size));
    // The mode of the file that was refused is not there either.
    assert!(desk.fails("mode resize").contains("resize"));
    desk.write(&BAD.replace("bogus_word 1", "").replace("nokey", "x"));
    desk.succeeds("reload");
    // Now its gaps count: 30 for 10 on each side.
    let smaller = (size.0 - 40, size.1 - 40);
    assert_eq!(app.wait_for_size(smaller), smaller);
    desk.succeeds("mode resize; mode default");

    // A file that is gone is an error too.
    std::fs::remove_file(&desk.path).expect("remove");
    assert!(desk.fails("reload").contains("cannot be read"));
}

/// Without a host too: nobody is locked out by a slip in the file.
#[test]
fn a_file_that_cannot_be_read_starts_with_the_built_in_settings() {
    let desk = Desk::new("config.toml", "xwayland = \"disable\"\n[layout\n");
    assert!(desk.shows_box());
    let first = next(&mut desk.subscribe());
    assert_eq!(first["in_force"], "defaults");
    assert_eq!(lines(&first["errors"]), [2]);
    desk.write("xwayland = \"disable\"\n");
    desk.succeeds("reload");
    assert!(!desk.shows_box());
}

#[test]
fn a_click_closes_it_and_no_window_gets_the_click() {
    let desk = Desk::new("config", BAD);
    let mut app = WaylandTestClient::connect(&desk.comp.wayland_socket);
    app.open_toplevel("app", "app");
    app.commit_solid_shm_buffer(0xFF20_4080);
    let app_there = |frame: &RgbaFrame| frame.pixel(ON_BOX.0, H / 2);
    let before = desk.picture();
    assert_ne!(before.pixel(ON_BOX.0, ON_BOX.1), app_there(&before));

    app.pump(std::time::Duration::from_millis(50));
    app.clear_input_events();
    desk.run(&format!("poise_click {} {}", ON_BOX.0, ON_BOX.1));
    let after = desk.picture();
    app.pump(std::time::Duration::from_millis(50));
    assert!(clicks(&app) == 0, "the window is below it");
    desk.run(&format!("poise_click {} {}", W / 2, H / 2));
    app.pump(std::time::Duration::from_millis(50));
    assert_eq!(clicks(&app), 2, "a press and a release");
    assert_ne!(
        before.pixel(ON_BOX.0, ON_BOX.1),
        after.pixel(ON_BOX.0, ON_BOX.1)
    );

    // It comes back with the next failure, and the command closes it.
    desk.fails("reload");
    let again = desk.picture();
    assert_eq!(
        before.pixel(ON_BOX.0, ON_BOX.1),
        again.pixel(ON_BOX.0, ON_BOX.1)
    );
    desk.succeeds("poise_config_error close");
    let closed = desk.picture();
    assert_eq!(
        after.pixel(ON_BOX.0, ON_BOX.1),
        closed.pixel(ON_BOX.0, ON_BOX.1)
    );
}

#[test]
fn a_panel_gets_the_errors_and_can_show_them_instead() {
    let desk = Desk::new("config", &format!("{BAD}poise_config_error off\n"));
    assert!(!desk.shows_box(), "off is for a panel that shows them");
    let mut events = desk.subscribe();
    let first = next(&mut events);
    assert_eq!(first["change"], "failed");
    assert_eq!(first["first"], true);
    assert_eq!(first["in_force"], "rest");
    assert_eq!(first["path"], desk.path.to_str().unwrap());
    assert_eq!(lines(&first["errors"]), [5, 6]);
    assert_eq!(lines(&first["warnings"]), [4]);
    let error = &first["errors"][0];
    assert_eq!(error["file"], desk.path.to_str().unwrap());
    assert_eq!(error["directive"], "bogus_word");
    assert!(error["message"].as_str().unwrap().contains("bogus_word"));

    desk.fails("reload");
    let failed = next(&mut events);
    assert_eq!(failed["first"], false);
    assert_eq!(failed["in_force"], "before");

    desk.write(GOOD);
    desk.succeeds("reload");
    let loaded = next(&mut events);
    assert_eq!(loaded["change"], "loaded");
    assert_eq!(loaded["in_force"], "all");
    assert_eq!(lines(&loaded["errors"]), [0; 0]);
}

/// The commands that said "done" and did nothing.
#[test]
fn a_command_that_does_nothing_says_so() {
    let desk = Desk::new("config", GOOD);
    for command in [
        "inhibit_idle open",
        "input type:keyboard tap enabled",
        "seat * keyboard_grouping none",
        "workspace 3 output HEADLESS-1",
        "mode nothing",
        "output NOPE-1 power off",
        "output * bg /not/there.png fill",
        "output * subpixel rgb",
        "layer_effects bar 'blur perhaps'",
        "focus_follows_mouse no",
        "border none",
        "urgent enable",
        "poise_undo",
    ] {
        assert!(!desk.fails(command).is_empty(), "{command}");
    }
    let mut app = WaylandTestClient::connect(&desk.comp.wayland_socket);
    app.open_toplevel("app", "app");
    app.commit_solid_shm_buffer(0xFF20_4080);
    let reply = desk.run("border csd");
    assert_eq!(reply[0]["success"], true);
    assert!(
        reply[0]["warning"]
            .as_str()
            .expect("why")
            .contains("normal")
    );
    assert_eq!(desk.run("border none")[0].get("warning"), None);
    // Posture asks with this, and takes a failure for "the compositor slides my panels".
    let reply = desk.run("layer_effects \"posture-motion-probe\" \"motion probe\"");
    assert_eq!(reply[0]["success"], true, "{reply:?}");
    assert!(
        reply[0]["warning"]
            .as_str()
            .expect("why")
            .contains("not known")
    );
}
