//! Every message about pens that an app gets, in order: where a pen is, what it does, and how hard.
//!
//! Few people have a pen, so a mistake here would show late. The list is `told/pen.txt`, as in
//! `shell_messages.rs`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::Duration;

use poise_config::FocusFollowsMouse;
use poise_devices::recording::Recorder;
use poise_harness::HeadlessCompositor;
use poise_harness::common::{run, still_config};
use poise_harness::raw_client::{A, Event, RawClient, Window};
use poise_types::input::{
    Device, DeviceId, DeviceType, Input, InputEvent, Pen, PenAction, PenAxes, PenKind, PenTool,
};

use super::shell_messages::script::compare;

const PEN: &str = "1:3:Pen";

/// An app with two windows beside each other, and what it is told after each step.
struct Script {
    desk: HeadlessCompositor,
    app: RawClient,
    windows: [Window; 2],
    names: HashMap<u32, String>,
    text: String,
}

impl Script {
    fn start() -> Self {
        let mut config = still_config();
        config.focus_follows_mouse = FocusFollowsMouse::No;
        let desk = HeadlessCompositor::start_with_config(1000, 1000, config);
        let mut app = RawClient::connect(&desk.wayland_socket);
        let windows = ["left", "right"].map(|title| app.window(title));
        app.roundtrip();
        for w in windows {
            app.draw(w.surface, 500, 1000, 0xff33_66aa);
        }
        app.roundtrip();
        app.events.clear();
        let names = windows
            .map(|w| w.surface)
            .into_iter()
            .zip(["left", "right"]);
        Self {
            names: names.map(|(id, name)| (id, name.into())).collect(),
            desk,
            app,
            windows,
            text: String::new(),
        }
    }

    fn pens(&mut self, name: &str) -> u32 {
        let seat = self.app.global("wl_seat");
        let manager = self.app.global("zwp_tablet_manager_v2");
        let pens = self.app.call(manager, "get_tablet_seat", vec![A::O(seat)]);
        self.names.insert(pens, name.into());
        pens
    }

    fn name(&self, object: u32) -> &str {
        self.names.get(&object).map_or("?", |n| n)
    }

    fn line(&mut self, e: &Event) -> Option<String> {
        if !e.interface.starts_with("zwp_tablet_") {
            return None;
        }
        if let Some(kind) = e.name.strip_suffix("_added") {
            let all = self.names.values().filter(|n| n.starts_with(kind));
            let new = format!("{kind} {}", all.count() + 1);
            let line = format!("{}.{} {new}", self.name(e.object), e.name);
            self.names.insert(e.word(0), new);
            return Some(line);
        }
        let says = match &*e.name {
            "name" => e.text(0),
            "id" | "hardware_serial" | "hardware_id_wacom" => {
                format!("{:#x} {:#x}", e.word(0), e.word(1))
            }
            "type" => format!("{:#x}", e.word(0)),
            "capability" | "pressure" | "distance" => e.word(0).to_string(),
            "motion" | "tilt" => format!("{},{}", e.fixed(0), e.fixed(1)),
            "rotation" => e.fixed(0).to_string(),
            "slider" => e.int(0).to_string(),
            "wheel" => format!("{} {}", e.fixed(0), e.int(1)),
            "button" => format!("{:#x} {}", e.word(1), e.word(2)),
            "proximity_in" => format!("{} {}", self.name(e.word(1)), self.name(e.word(2))),
            _ => String::new(),
        };
        let line = format!("{}.{} {says}", self.name(e.object), e.name);
        Some(line.trim_end().to_owned())
    }

    /// `what` was done: note it, and what came of it.
    fn note(&mut self, what: &str) {
        self.app.roundtrip();
        writeln!(self.text, "{what}").unwrap();
        for e in std::mem::take(&mut self.app.events) {
            if let Some(line) = self.line(&e) {
                writeln!(self.text, "    {line}").unwrap();
            }
        }
    }

    fn device(&mut self, what: &str) {
        run(
            &self.desk,
            &format!("poise_test_screen_device {what} pen {PEN}"),
        );
        self.note(&format!("the tablet: {what}"));
    }

    fn tool(&mut self, what: &str) {
        run(&self.desk, &format!("poise_test_pen {PEN} {what}"));
        self.note(what);
    }

    /// Another tablet with a pen that has every axis, as its driver tells it.
    fn play(&mut self) {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("input");
        let mut recorder = Recorder::open(&path).expect("file");
        let tablet = Device {
            name: "Large tablet".into(),
            vendor: 0x56a,
            product: 0x357,
            types: vec![DeviceType::TabletTool],
            builtin: false,
            size_mm: Some((300.0, 200.0)),
            configurable: true,
        };
        let pen = |action, x, axes| {
            Input::Pen(Pen {
                tool: PenTool {
                    kind: PenKind::Airbrush,
                    serial: 0x1234_5678_9abc_def0,
                    wacom_id: 0x0010_0802,
                    pressure: true,
                    distance: true,
                    tilt: true,
                    rotation: true,
                    slider: true,
                    wheel: true,
                },
                action,
                at: (x, 0.5),
                by: (0.0, 0.0),
                axes,
            })
        };
        let none = PenAxes::default();
        let all = PenAxes {
            pressure: Some(0.25),
            distance: Some(0.0),
            tilt: Some((-12.5, 30.0)),
            rotation: Some(270.0),
            slider: Some(-0.5),
            wheel: Some((15.0, 1)),
        };
        let near = PenAxes {
            distance: Some(1.0),
            tilt: Some((1.0, 2.0)),
            ..none
        };
        let harder = PenAxes {
            pressure: Some(1.0),
            ..none
        };
        let button = |pressed| PenAction::Button {
            code: 0x14b,
            pressed,
        };
        let device = DeviceId::unique();
        for (ms, input) in [
            Input::Added(Box::new(tablet)),
            pen(PenAction::Near, 0.1, near),
            pen(PenAction::TipDown, 0.1, all),
            pen(PenAction::Move, 0.1005, harder),
            pen(button(true), 0.1005, none),
            pen(PenAction::Move, 0.9, none),
            pen(
                PenAction::TipUp,
                0.9,
                PenAxes {
                    pressure: Some(0.0),
                    ..none
                },
            ),
            pen(button(false), 0.9, none),
            pen(PenAction::Away, 0.9, none),
            Input::Removed,
        ]
        .into_iter()
        .enumerate()
        {
            let time = Duration::from_millis(ms as u64);
            let event = InputEvent {
                device,
                time,
                input,
            };
            recorder.write(&event).expect("written");
        }
        run(&self.desk, &format!("poise_test_play {}", path.display()));
        self.note("a stroke with every axis");
    }
}

#[test]
fn a_day_with_a_pen() {
    let mut s = Script::start();
    let pens = s.pens("pens");
    s.note("an app asks for pens");
    s.device("add");
    s.tool("pen in 0.1 0.2");
    s.tool("pen move 0.2 0.2 0 5 6");
    s.tool("pen down 0.2 0.2 0.5 10 -20");
    s.tool("pen move 0.7 0.2 1 10 -20");
    s.tool("pen up 0.7 0.2");
    s.tool("pen press 0.7 0.3 331");
    s.tool("pen release 0.7 0.3 331");
    s.tool("pen press 0.7 0.3 331");
    s.tool("pen move 0.1 0.3");
    s.tool("pen release 0.1 0.3 331");
    s.tool("pen out 0.1 0.3");
    s.tool("eraser in 0.1 0.3 0 0 0");
    s.tool("eraser down 0.1 0.3");
    s.tool("eraser out 0.1 0.3");
    s.play();

    s.pens("more pens");
    s.note("the same app asks again");
    s.tool("pen in 0.1 0.2");
    s.app.call(pens, "destroy", vec![]);
    s.note("it lets go of the first");
    s.tool("pen move 0.1 0.3");
    s.tool("pen down 0.1 0.3");
    s.device("remove");
    s.device("add");
    s.tool("pen in 0.1 0.2");
    s.tool("pen down 0.1 0.2");
    // The other goes first: it would take the place of this one, sooner or later.
    for window in [s.windows[1], s.windows[0]] {
        s.app.close_window(window);
    }
    s.note("its window goes");
    s.tool("pen move 0.1 0.3");
    s.tool("pen up 0.1 0.3");
    s.tool("pen move 0.1 0.4");
    s.tool("pen out 0.1 0.4");
    compare("pen", &s.text);
}
