//! `input` for one device, for a type and for all: in the config, at a reload, as a command, and
//! for a device that is plugged in; and what `get_inputs` and the `input` event tell. The devices
//! stand in for real ones: what libinput makes of the settings is not tested here.

use std::path::PathBuf;

use poise_harness::HeadlessCompositor;
use poise_harness::raw_client::RawClient;
use poise_ipc::{EventType, IpcClient, MessageType};
use serde_json::Value;

const MOUSE: &str = "7:1:Mouse";
const OTHER_MOUSE: &str = "7:2:Other";
const PAD: &str = "7:3:Pad";
const SWEDISH: &str = "8:1:Swedish";
const ENGLISH: &str = "8:2:English";
/// `;` on an English keyboard, `ö` on a Swedish one.
const KEY: u32 = 39;

struct Desk {
    comp: HeadlessCompositor,
    path: PathBuf,
    _dir: tempfile::TempDir,
}

impl Desk {
    fn new(config: &str) -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("config");
        std::fs::write(&path, config).expect("write");
        let comp = HeadlessCompositor::start_with_config_file(800, 600, path.clone());
        Self {
            comp,
            path,
            _dir: dir,
        }
    }

    fn reload(&self, config: &str) {
        std::fs::write(&self.path, config).expect("write");
        self.ok("reload");
    }

    fn run(&self, command: &str) -> Value {
        let reply = self.comp.run_command(command);
        serde_json::from_str(&reply).unwrap_or_else(|_| panic!("{command}: {reply}"))
    }

    fn ok(&self, command: &str) {
        let reply = self.run(command);
        assert_eq!(reply[0]["success"], true, "{command}: {reply}");
        assert_eq!(reply[0].get("warning"), None, "{command}: {reply}");
    }

    fn fails(&self, command: &str) -> String {
        let reply = self.run(command);
        assert_eq!(reply[0]["success"], false, "{command}: {reply}");
        reply[0]["error"].as_str().expect("a reason").to_owned()
    }

    fn plug_in(&self, ty: &str, identifier: &str) {
        self.ok(&format!("poise_test_device add {ty} {identifier}"));
    }

    fn unplug(&self, ty: &str, identifier: &str) {
        self.ok(&format!("poise_test_device remove {ty} {identifier}"));
    }

    fn press(&self, keyboard: &str) {
        for down in [1, 0] {
            self.ok(&format!("poise_test_device_key {keyboard} {KEY} {down}"));
        }
    }

    fn mode(&self) -> String {
        let reply = self.comp.ipc().send(MessageType::GetBindingState, &[]);
        let state: Value = serde_json::from_slice(&reply.expect("mode").payload).expect("json");
        state["name"].as_str().expect("a name").to_owned()
    }

    fn device(&self, identifier: &str) -> Value {
        let reply = self.comp.ipc().send(MessageType::GetInputs, &[]);
        let all: Value = serde_json::from_slice(&reply.expect("inputs").payload).expect("json");
        let mut all = all.as_array().expect("a list").iter();
        all.find(|d| d["identifier"] == identifier)
            .unwrap_or_else(|| panic!("{identifier} is not there"))
            .clone()
    }

    fn libinput(&self, identifier: &str, setting: &str) -> Value {
        self.device(identifier)["libinput"][setting].clone()
    }
}

#[test]
fn a_device_plugged_in_gets_its_own_settings_before_those_of_its_type() {
    let desk = Desk::new(&format!(
        "input {MOUSE} pointer_accel 0.5\n\
         input type:pointer {{\npointer_accel 0.25\nleft_handed enabled\n}}\n\
         input * {{\npointer_accel -1\nnatural_scroll enabled\n}}\n"
    ));
    desk.plug_in("pointer", MOUSE);
    desk.plug_in("pointer", OTHER_MOUSE);
    desk.plug_in("touchpad", PAD);
    for (device, accel) in [(MOUSE, 0.5), (OTHER_MOUSE, 0.25), (PAD, -1.0)] {
        assert_eq!(desk.libinput(device, "accel_speed"), accel, "{device}");
        assert_eq!(desk.libinput(device, "natural_scroll"), "enabled");
    }
    assert_eq!(desk.libinput(MOUSE, "left_handed"), "enabled");
    assert_eq!(desk.libinput(PAD, "left_handed"), Value::Null);
    assert_eq!(
        desk.libinput(MOUSE, "tap"),
        Value::Null,
        "a mouse has no tap"
    );
}

#[test]
fn a_reload_changes_the_devices_that_are_there() {
    let desk = Desk::new("input type:touchpad tap enabled\n");
    desk.plug_in("touchpad", PAD);
    assert_eq!(desk.libinput(PAD, "tap"), "enabled");
    desk.reload(&format!("input {PAD} click_method button_areas\n"));
    assert_eq!(desk.libinput(PAD, "tap"), "disabled", "Poise's default");
    assert_eq!(desk.libinput(PAD, "click_method"), "button_areas");
    // The one that comes back is not forgotten.
    desk.unplug("touchpad", PAD);
    desk.plug_in("touchpad", PAD);
    assert_eq!(desk.libinput(PAD, "click_method"), "button_areas");
}

#[test]
fn a_command_changes_what_it_names_until_a_reload() {
    let config = format!("input {MOUSE} left_handed enabled\n");
    let desk = Desk::new(&config);
    desk.plug_in("pointer", MOUSE);
    desk.plug_in("pointer", OTHER_MOUSE);
    // As sway: a command for all is for this one too.
    desk.ok("input type:pointer left_handed disabled");
    assert_eq!(desk.libinput(MOUSE, "left_handed"), "disabled");
    desk.ok(&format!("input {OTHER_MOUSE} left_handed enabled"));
    assert_eq!(desk.libinput(OTHER_MOUSE, "left_handed"), "enabled");
    assert_eq!(desk.libinput(MOUSE, "left_handed"), "disabled");
    desk.reload(&config);
    assert_eq!(desk.libinput(MOUSE, "left_handed"), "enabled");
    assert_ne!(desk.libinput(OTHER_MOUSE, "left_handed"), "enabled");
}

#[test]
fn a_touchpad_goes_off_and_on_by_one_command() {
    let desk = Desk::new("");
    desk.plug_in("touchpad", PAD);
    for now in ["disabled", "enabled", "disabled"] {
        desk.ok(&format!("input {PAD} events toggle enabled disabled"));
        assert_eq!(desk.libinput(PAD, "send_events"), now);
    }
    desk.ok("input type:touchpad events toggle disabled_on_external_mouse enabled");
    assert_eq!(
        desk.libinput(PAD, "send_events"),
        "disabled_on_external_mouse"
    );
}

#[test]
fn a_command_that_no_device_can_do_says_so() {
    let desk = Desk::new("");
    desk.plug_in("pointer", MOUSE);
    assert!(
        desk.fails(&format!("input {MOUSE} tap enabled"))
            .contains("pointer")
    );
    assert!(
        desk.fails("input 9:9:Nobody events toggle")
            .contains("no input device")
    );
    assert!(
        desk.fails("input type:pointer tap enabled")
            .contains("touchpads")
    );
    assert!(
        desk.fails("input * pointer_accel 3")
            .contains("out of range")
    );
    assert!(
        desk.fails("input * xkb_switch_layout 5")
            .contains("no layout 5")
    );
    assert!(desk.fails("input * tapp enabled").contains("unknown"));
    let later = desk.run("input 9:9:Nobody left_handed enabled");
    assert_eq!(later[0]["success"], true);
    let warning = later[0]["warning"].as_str().expect("a warning");
    assert!(warning.contains("no input device"), "{warning}");
    desk.plug_in("pointer", "9:9:Nobody");
    assert_eq!(desk.libinput("9:9:Nobody", "left_handed"), "enabled");
}

#[test]
fn each_touchpad_scrolls_by_its_own_factor() {
    let desk = Desk::new(&format!(
        "input type:touchpad scroll_factor 0.5\ninput {PAD} scroll_factor 2\n"
    ));
    desk.plug_in("touchpad", PAD);
    desk.plug_in("touchpad", "7:4:Pad");
    let mut client = RawClient::connect(&desk.comp.wayland_socket);
    let seat = client.global("wl_seat");
    let pointer = client.call(seat, "get_pointer", vec![]);
    let window = client.window("app");
    client.draw(window.surface, 800, 600, 0xff33_66aa);
    client.roundtrip();
    desk.ok("poise_motion_abs 400 300");
    for (device, moved) in [(PAD, 20.0), ("7:4:Pad", 5.0)] {
        client.events.clear();
        desk.ok(&format!("poise_test_device_scroll {device} 10"));
        client.roundtrip();
        let axis = client.expect(pointer, "axis");
        assert_eq!(f64::from(axis.word(2) as i32) / 256.0, moved, "{device}");
    }
    assert_eq!(desk.device(PAD)["scroll_factor"], 2.0);
}

/// What an app hears of scrolling, by what scrolls. A wheel keeps both its forms: the distance, and
/// 120ths of a step for the apps that count steps.
#[test]
fn an_app_hears_how_far_and_by_what_a_device_scrolled() {
    let desk = Desk::new(&format!("input {OTHER_MOUSE} scroll_factor 0.5\n"));
    for mouse in [MOUSE, OTHER_MOUSE] {
        desk.plug_in("pointer", mouse);
    }
    desk.plug_in("touchpad", PAD);
    let mut client = RawClient::connect(&desk.comp.wayland_socket);
    let seat = client.global("wl_seat");
    let pointer = client.call(seat, "get_pointer", vec![]);
    let window = client.window("app");
    client.draw(window.surface, 800, 600, 0xff33_66aa);
    client.roundtrip();
    desk.ok("poise_motion_abs 400 300");
    for (scroll, heard) in [
        // A touchpad without a setting scrolls 0.35 times as far.
        ("7:3:Pad 10", vec!["source 1", "axis 0 3.5"]),
        ("7:3:Pad -2.5", vec!["source 1", "axis 0 -0.875"]),
        ("7:3:Pad 0", vec!["source 1", "stop 0"]),
        (
            "7:1:Mouse 15 120",
            vec!["source 0", "v120 0 120", "axis 0 15"],
        ),
        // Less than a step, and back again: nothing is added up or kept.
        (
            "7:1:Mouse 3.75 30",
            vec!["source 0", "v120 0 30", "axis 0 3.75"],
        ),
        (
            "7:1:Mouse -3.75 -30",
            vec!["source 0", "v120 0 -30", "axis 0 -3.75"],
        ),
        (
            "7:2:Other 15 120",
            vec!["source 0", "v120 0 60", "axis 0 7.5"],
        ),
        (
            "7:2:Other 0.125 1",
            vec!["source 0", "v120 0 1", "axis 0 0.0625"],
        ),
        ("7:1:Mouse 4 continuous", vec!["source 2", "axis 0 4"]),
        // Only fingers are lifted.
        ("7:1:Mouse 0 continuous", vec!["source 2"]),
    ] {
        client.events.clear();
        desk.ok(&format!("poise_test_device_scroll {scroll}"));
        client.roundtrip();
        let said: Vec<String> = client
            .events
            .iter()
            .filter(|e| e.object == pointer)
            .filter_map(|e| match &*e.name {
                "axis" => {
                    let distance = f64::from(e.word(2) as i32) / 256.0;
                    Some(format!("axis {} {distance}", e.word(1)))
                }
                "axis_source" => Some(format!("source {}", e.word(0))),
                "axis_value120" => Some(format!("v120 {} {}", e.word(0), e.word(1) as i32)),
                "axis_stop" => Some(format!("stop {}", e.word(1))),
                _ => None,
            })
            .collect();
        assert_eq!(said, heard, "{scroll}");
    }
}

const TWO_KEYBOARDS: &str = "input type:keyboard xkb_layout us\n\
     input 8:1:Swedish {\nxkb_layout se\nrepeat_rate 11\n}\n\
     bindsym odiaeresis mode se\nbindsym semicolon mode us\n\
     mode se {\nbindsym semicolon mode us\n}\nmode us {\nbindsym odiaeresis mode se\n}\n";

#[test]
fn each_keyboard_types_with_its_own_layout() {
    let desk = Desk::new(TWO_KEYBOARDS);
    desk.plug_in("keyboard", SWEDISH);
    desk.plug_in("keyboard", ENGLISH);
    let mut client = RawClient::connect(&desk.comp.wayland_socket);
    let seat = client.global("wl_seat");
    let keyboard = client.call(seat, "get_keyboard", vec![]);
    let window = client.window("app");
    client.draw(window.surface, 800, 600, 0xff33_66aa);
    client.roundtrip();
    for (device, mode, rate) in [
        (SWEDISH, "se", 11),
        (ENGLISH, "us", 40),
        (SWEDISH, "se", 11),
    ] {
        client.events.clear();
        desk.press(device);
        assert_eq!(desk.mode(), mode);
        client.roundtrip();
        assert_eq!(client.count(keyboard, "keymap"), 1, "{device}");
        assert_eq!(client.expect(keyboard, "repeat_info").word(0), rate);
        client.events.clear();
        desk.press(device);
        client.roundtrip();
        assert_eq!(client.count(keyboard, "keymap"), 0, "only when it changes");
    }
    assert_eq!(desk.device(SWEDISH)["xkb_layout_names"][0], "Swedish");
    assert_eq!(desk.device(SWEDISH)["repeat_rate"], 11);
    assert_eq!(desk.device(ENGLISH)["xkb_layout_names"][0], "English (US)");
}

/// Or a held Shift would let go, and a key would come up as another.
#[test]
fn the_layout_waits_while_a_key_of_another_keyboard_is_held() {
    let desk = Desk::new(TWO_KEYBOARDS);
    desk.plug_in("keyboard", SWEDISH);
    desk.plug_in("keyboard", ENGLISH);
    desk.ok(&format!("poise_test_device_key {ENGLISH} 30 1"));
    desk.press(SWEDISH);
    assert_eq!(desk.mode(), "us");
    desk.ok(&format!("poise_test_device_key {ENGLISH} 30 0"));
    desk.press(SWEDISH);
    assert_eq!(desk.mode(), "se");
}

#[test]
fn num_lock_stays_on_from_keyboard_to_keyboard() {
    let desk = Desk::new(&format!(
        "{TWO_KEYBOARDS}input * {{\nxkb_numlock enabled\nxkb_capslock enabled\n}}\n"
    ));
    desk.plug_in("keyboard", SWEDISH);
    let mut client = RawClient::connect(&desk.comp.wayland_socket);
    let seat = client.global("wl_seat");
    let keyboard = client.call(seat, "get_keyboard", vec![]);
    let window = client.window("app");
    client.draw(window.surface, 800, 600, 0xff33_66aa);
    client.roundtrip();
    client.events.clear();
    desk.press(SWEDISH);
    client.roundtrip();
    let last = client.of(keyboard, "modifiers").last().expect("modifiers");
    // Num Lock is Mod2, Caps Lock is Lock.
    assert_eq!(last.word(3), 0x12, "the app is told too");
}

#[test]
fn the_layout_switches_by_command_and_panels_hear_of_it() {
    let desk = Desk::new("input * xkb_layout us,se\n");
    let mut panel = IpcClient::connect(&desk.comp.ipc_socket).expect("panel");
    panel.subscribe(&["input"]).expect("subscribe");
    let mut next = || -> Value {
        loop {
            let event = panel.next_event().expect("event");
            assert_eq!(event.msg_type, EventType::Input as u32);
            let event: Value = serde_json::from_slice(&event.payload).expect("json");
            // Poise may still be adding its own devices when the panel comes.
            let own = event["input"]["name"].as_str().expect("name");
            if event["change"] != "added" || !own.starts_with("poise-") {
                return event;
            }
        }
    };
    let keyboard = "1:1:poise-keyboard";
    for (command, layout) in [
        ("next", "Swedish"),
        ("next", "English (US)"),
        ("prev", "Swedish"),
        ("0", "English (US)"),
    ] {
        desk.ok(&format!("input type:keyboard xkb_switch_layout {command}"));
        let event = next();
        assert_eq!(event["change"], "xkb_layout");
        assert_eq!(event["input"]["identifier"], keyboard);
        assert_eq!(event["input"]["xkb_active_layout_name"], layout);
        assert_eq!(desk.device(keyboard)["xkb_active_layout_name"], layout);
    }
    desk.plug_in("pointer", MOUSE);
    let added = next();
    assert_eq!(added["change"], "added");
    assert_eq!(added["input"]["identifier"], MOUSE);
    desk.ok("input type:pointer natural_scroll enabled");
    let mut changed: Vec<String> = Vec::new();
    for _ in 0..2 {
        let event = next();
        assert_eq!(event["change"], "libinput_config");
        assert_eq!(event["input"]["libinput"]["natural_scroll"], "enabled");
        changed.push(event["input"]["identifier"].as_str().unwrap().to_owned());
    }
    assert_eq!(changed, ["2:1:poise-pointer", MOUSE]);
    desk.unplug("pointer", MOUSE);
    assert_eq!(next()["change"], "removed");
    desk.reload("input * xkb_layout se\n");
    let keymap = next();
    assert_eq!(keymap["change"], "xkb_keymap");
    assert_eq!(keymap["input"]["xkb_active_layout_name"], "Swedish");
}

/// Posture's layout button sends this.
#[test]
fn an_app_hears_the_new_layout() {
    let desk = Desk::new("input * xkb_layout us,se,de\n");
    let mut client = RawClient::connect(&desk.comp.wayland_socket);
    let seat = client.global("wl_seat");
    let keyboard = client.call(seat, "get_keyboard", vec![]);
    let window = client.window("app");
    client.draw(window.surface, 800, 600, 0xff33_66aa);
    client.roundtrip();
    for (command, layout) in [("next", 1), ("2", 2), ("next", 0), ("prev", 2)] {
        client.events.clear();
        desk.ok(&format!("input type:keyboard xkb_switch_layout {command}"));
        client.roundtrip();
        let told = client.of(keyboard, "modifiers").last().expect("modifiers");
        assert_eq!(told.word(4), layout, "{command}");
        let index = &desk.device("1:1:poise-keyboard")["xkb_active_layout_index"];
        assert_eq!(*index, layout, "{command}");
    }
}

#[test]
fn a_keymap_file_takes_the_place_of_the_names() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("own.xkb");
    std::fs::write(
        &file,
        "xkb_keymap {\nxkb_keycodes { include \"evdev+aliases(qwerty)\" };\n\
         xkb_types { include \"complete\" };\nxkb_compat { include \"complete\" };\n\
         xkb_symbols { include \"pc+de+inet(evdev)\" };\n};\n",
    )
    .expect("write");
    let desk = Desk::new(&format!(
        "input * xkb_layout se\ninput * xkb_file {}\n",
        file.display()
    ));
    let names = &desk.device("1:1:poise-keyboard")["xkb_layout_names"];
    assert_eq!(names[0], "German");
}

#[test]
fn a_touchscreen_covers_a_region_and_uses_a_part_of_itself() {
    // A place in the window is a place on the screen.
    let desk = Desk::new(
        "gaps inner 0\ndefault_border none\npoise_edge animation open off\ninput 1:2:Glass {\nmap_to_region 100 200 400 100\nmap_from_region 0.5x0.0 1.0x1.0\n}\n\
         input 1:3:Glass map_from_region 0x0mm 100x100mm\n",
    );
    for glass in ["1:2:Glass", "1:3:Glass"] {
        desk.ok(&format!("poise_test_screen_device add touch {glass}"));
    }
    let mut client = RawClient::connect(&desk.comp.wayland_socket);
    let seat = client.global("wl_seat");
    let touch = client.call(seat, "get_touch", vec![]);
    let window = client.window("app");
    client.draw(window.surface, 800, 600, 0xff33_66aa);
    client.roundtrip();
    // The test's touchscreens are 200 by 100 mm.
    for (glass, at, want) in [
        ("1:2:Glass", "0.75 0.5", (300.0, 250.0)),
        ("1:2:Glass", "0.25 0.0", (100.0, 200.0)),
        ("1:3:Glass", "0.25 0.5", (400.0, 300.0)),
    ] {
        client.events.clear();
        desk.ok(&format!("poise_test_touch {glass} down 0 {at}"));
        desk.ok(&format!("poise_test_touch {glass} up 0"));
        client.roundtrip();
        let down = client.expect(touch, "down");
        let place = |i: usize| f64::from(down.word(i) as i32) / 256.0;
        assert_eq!((place(4), place(5)), want, "{glass} {at}");
    }
}

#[test]
fn a_binding_changes_a_device() {
    let desk = Desk::new("bindsym semicolon input type:touchpad events toggle\n");
    desk.press("1:1:poise-keyboard");
    assert_eq!(
        desk.libinput("2:2:poise-touchpad", "send_events"),
        "disabled"
    );
}

/// What `poise --record-input` wrote of a mouse, in another Poise.
#[test]
fn what_was_recorded_is_played() {
    use poise_types::input::{Device, DeviceId, DeviceType, Input, InputEvent, Scroll, ScrollBy};
    let desk = Desk::new("input 7:1:Mouse scroll_factor 2\n");
    let mut client = RawClient::connect(&desk.comp.wayland_socket);
    let seat = client.global("wl_seat");
    let pointer = client.call(seat, "get_pointer", vec![]);
    let window = client.window("app");
    client.draw(window.surface, 800, 600, 0xff33_66aa);
    client.roundtrip();
    desk.ok("poise_motion_abs 300 300");
    client.roundtrip();
    client.events.clear();
    desk.ok("poise_motion_abs 400 300");
    client.roundtrip();
    let place = |client: &mut RawClient| {
        let moved = client.expect(pointer, "motion");
        [1, 2].map(|i| f64::from(moved.word(i) as i32) / 256.0)
    };
    let before = place(&mut client);
    client.events.clear();

    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("input");
    let mut recorder = poise_devices::recording::Recorder::open(&path).expect("file");
    let mouse = Device {
        name: "Mouse".into(),
        vendor: 7,
        product: 1,
        types: vec![DeviceType::Pointer],
        builtin: false,
        size_mm: None,
        configurable: true,
    };
    let (by, unaccelerated) = ((10.0, -5.0), (20.0, -10.0));
    let down = ScrollBy {
        distance: 15.0,
        v120: Some(120.0),
    };
    let scroll = Scroll {
        vertical: Some(down),
        ..Scroll::default()
    };
    let code = 0x110;
    let device = DeviceId::unique();
    for (ms, input) in [
        (0, Input::Added(Box::new(mouse))),
        (1, Input::Motion { by, unaccelerated }),
        (
            2,
            Input::Button {
                code,
                pressed: true,
            },
        ),
        (3, Input::Scroll(scroll)),
        // Unplugged with the button down: libinput lets go of it first.
        (
            4,
            Input::Button {
                code,
                pressed: false,
            },
        ),
        (5, Input::Removed),
    ] {
        let time = std::time::Duration::from_millis(ms);
        let event = InputEvent {
            device,
            time,
            input,
        };
        recorder.write(&event).expect("written");
    }
    desk.ok(&format!("poise_test_play {}", path.display()));
    client.roundtrip();
    let after = place(&mut client);
    // The app's picture is a little larger than its window, and its pixels count.
    let moved = [after[0] - before[0], after[1] - before[1]];
    assert!(
        (moved[0] - 10.0).abs() < 0.5 && (moved[1] + 5.0).abs() < 0.5,
        "{moved:?}"
    );
    let buttons: Vec<u32> = client.of(pointer, "button").map(|e| e.word(3)).collect();
    assert_eq!(buttons, [1, 0]);
    let axis = client.expect(pointer, "axis");
    assert_eq!(f64::from(axis.word(2) as i32) / 256.0, 30.0);
    let input: Value = serde_json::from_str(&desk.comp.inspect("input")).expect("json");
    assert_eq!(
        input["held"],
        serde_json::json!({ "keys": [], "buttons": [] })
    );
    let reply = desk.comp.ipc().send(MessageType::GetInputs, &[]);
    let all: Value = serde_json::from_slice(&reply.expect("inputs").payload).expect("json");
    assert!(
        all.as_array()
            .expect("a list")
            .iter()
            .all(|d| d["name"] != "Mouse")
    );
}
