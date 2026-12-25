//! Which look draws: edge unless the config says otherwise, and another one from the moment that
//! `poise_look` is run or the config names it (docs/LOOK_EDGE.md).

use std::path::Path;
use std::time::Duration;

use poise_config::{LookKind, PoiseConfig, XwaylandMode};
use poise_harness::{HeadlessCompositor, WaylandTestClient};

const W: u32 = 1000;
const H: u32 = 600;

fn plain() -> PoiseConfig {
    let mut config = PoiseConfig {
        xwayland: XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    config.appearance.animate_layout = false;
    config
}

struct Desk {
    comp: HeadlessCompositor,
    apps: Vec<(WaylandTestClient, u32)>,
}

impl Desk {
    /// Two tiles, one with a subsurface, and a floating window; the second workspace has one more.
    fn new(config: PoiseConfig) -> Self {
        let comp = HeadlessCompositor::start_with_gles(W, H, config, false);
        let mut desk = Self {
            comp,
            apps: Vec::new(),
        };
        desk.run("workspace 2");
        desk.open("hidden", 0xFF80_8020);
        desk.run("workspace 1");
        desk.open("left", 0xFF20_4080);
        desk.apps[1].0.attach_child_subsurface(20, 20, 60, 40);
        desk.open("right", 0xFF80_2040);
        desk.open("loose", 0xFF20_8040);
        desk.run("floating enable");
        desk.run("resize set 300 200");
        desk.run("move position 500 300");
        desk
    }

    fn open(&mut self, name: &str, color: u32) {
        let mut app = WaylandTestClient::connect(&self.comp.wayland_socket);
        app.open_toplevel(name, name);
        app.commit_solid_shm_buffer(color);
        self.apps.push((app, color));
        self.settle();
    }

    fn run(&self, command: &str) {
        let reply = self.comp.run_command(command);
        assert!(reply.contains("\"success\": true"), "{command}: {reply}");
    }

    /// Every app draws at the size it was told last.
    fn settle(&mut self) {
        for _ in 0..3 {
            for (app, color) in &mut self.apps {
                app.pump(Duration::from_millis(20));
                app.commit_solid_shm_buffer(*color);
            }
        }
        self.comp.tick_ms(1000.0);
    }

    fn picture(&mut self) -> Vec<u8> {
        self.settle();
        self.comp.capture().data
    }

    fn with(look: LookKind) -> Vec<u8> {
        let mut config = plain();
        config.appearance.look = look;
        Self::new(config).picture()
    }
}

/// Pictures are too long for the message of `assert_eq!`.
fn same(a: &[u8], b: &[u8]) -> bool {
    let differ = a.chunks(4).zip(b.chunks(4)).filter(|(a, b)| {
        let far = |(a, b): (&u8, &u8)| a.abs_diff(*b) > 2;
        a.iter().zip(b.iter()).any(far)
    });
    let differ = differ.count();
    eprintln!("{differ} pixels differ");
    a.len() == b.len() && differ == 0
}

#[test]
fn a_config_without_a_look_starts_with_edge() {
    let default = Desk::new(plain()).picture();
    assert!(same(&default, &Desk::with(LookKind::Edge)));
    assert!(!same(&default, &Desk::with(LookKind::Retro)));
}

/// A look that took over draws what it draws from the start, with nothing of the last one left.
#[test]
fn another_look_takes_over_at_once_and_leaves_nothing_behind() {
    let edge = Desk::with(LookKind::Edge);
    let retro = Desk::with(LookKind::Retro);
    let mut desk = Desk::new(plain());
    assert!(same(&desk.picture(), &edge));
    for (name, want) in [
        ("retro", &retro),
        ("edge", &edge),
        ("retro", &retro),
        // The look that is gone.
        ("fx", &edge),
        // The name that retro had.
        ("win31", &retro),
        ("edge", &edge),
    ] {
        desk.run(&format!("poise_look {name}"));
        assert!(same(&desk.picture(), want), "after poise_look {name}");
    }
    // Two in a row, before a frame.
    desk.run("poise_look retro; poise_look edge");
    assert!(same(&desk.picture(), &edge));
    let reply = desk.comp.run_command("poise_look motif");
    assert!(reply.contains("edge|retro"), "{reply}");
}

#[test]
fn a_reload_changes_the_look_only_when_the_file_names_another() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("config");
    let write = |path: &Path, text: &str| std::fs::write(path, text).expect("write");
    write(&path, "gaps inner 4\n");
    let comp = HeadlessCompositor::start_with_config_file(W, H, path.clone());
    let set = || {
        let dump: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_debug_dump")).expect("json");
        dump["set_at_runtime"]["look"].clone()
    };
    let reply = comp.run_command("poise_look retro");
    assert!(reply.contains("\"success\": true"), "{reply}");
    assert_eq!(set(), "retro");
    write(&path, "gaps inner 4\ncorner_radius 3\n");
    comp.run_command("reload");
    assert_eq!(set(), "retro", "other settings changed");
    // A line from when there was another look reads as edge, which the config has already.
    write(&path, "poise_look fx\n");
    comp.run_command("reload");
    assert_eq!(set(), "retro", "an old line names no other look");
    for name in ["win31", "retro"] {
        write(&path, &format!("poise_look {name}\n"));
        comp.run_command("reload");
        assert_eq!(
            set(),
            serde_json::Value::Null,
            "{name}: the look is the file's"
        );
    }
    write(&path, "gaps inner 4\n");
    comp.run_command("reload");
    assert_eq!(set(), serde_json::Value::Null);
}
