//! What Poise draws beside windows: the overview, the switchers, pins, notices, questions and the
//! marks under a hand. A change that is said to change nothing to be seen changes nothing here.
//!
//! Each part is compared in two ways. As text, in both looks ([`crate::paint_text`]), which finds a
//! colour that is off by one step and a length that is off by a hundredth. And as a picture, where not
//! one pixel may differ by more than rounding, which finds what the renderer does with it.
//!
//! `just update-goldens` writes the lists in `tests/paint/` and the pictures in `tests/goldens/` anew:
//! look at each one that changed.

use std::path::Path;

use crate::paint_text::paint_text;
use crate::rig::{Rig, SCREEN, Shown};
use LookKind::{Edge, Retro};
use poise_config::{LookKind, PoiseConfig};
use poise_golden::Golden as _;
use poise_shell::{AskedShortcut, Event, Modifiers, ShortcutId, ShortcutSession};

/// Compare `shown` with the list `<name>.txt`.
fn same_text(name: &str, shown: &Shown) {
    let text = paint_text(shown, SCREEN);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/paint/{name}.txt"));
    if std::env::var_os("POISE_UPDATE_GOLDENS").is_some() {
        std::fs::write(&path, text).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap_or_default();
    if want == text {
        return;
    }
    let without = |lines: &str, sign: char, other: &str| -> String {
        let other: Vec<&str> = other.lines().collect();
        let only = lines.lines().filter(|l| !other.contains(l));
        only.map(|l| format!("{sign} {l}\n")).collect()
    };
    panic!(
        "tests/paint/{name}.txt: something else is drawn\n{}{}\nall of it:\n{text}",
        without(&want, '-', &text),
        without(&text, '+', &want)
    );
}

/// Compare `shown` with the picture `beside_<name>.png`. Nothing else is as strict: what is drawn
/// here has no noise, so a single pixel is a change.
fn same_picture(name: &str, shown: &Shown) {
    let path = format!("tests/goldens/beside_{name}.png");
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    if let Err(why) = shown.draw().assert_matches_golden(path, 2, 0.0) {
        panic!("{why}");
    }
}

fn look_name(look: LookKind) -> &'static str {
    match look {
        Edge => "edge",
        Retro => "retro",
    }
}

/// For each part: its text in the looks that have it, and its picture in the first. Each is a test of
/// its own, so that they run beside each other.
macro_rules! parts {
    ($($name:ident: $first:ident $(, $other:ident)*;)*) => {
        $(mod $name {
            use super::*;

            #[test]
            fn text() {
                for look in [$first $(, $other)*] {
                    let name = format!("{}.{}", stringify!($name), look_name(look));
                    same_text(&name, &super::$name(look));
                }
            }

            #[test]
            fn picture() {
                same_picture(stringify!($name), &super::$name($first));
            }
        })*
    };
}

parts! {
    overview: Edge, Retro;
    overview_typed: Edge, Retro;
    overview_plate: Edge, Retro;
    overview_question: Edge, Retro;
    overview_carry: Edge, Retro;
    workspace_switcher: Edge, Retro;
    workspace_swipe: Edge, Retro;
    window_row: Edge, Retro;
    pins: Edge, Retro;
    config_notice: Edge, Retro;
    welcome: Edge, Retro;
    shortcut_question: Edge, Retro;
    agent_prompt: Edge, Retro;
    tile_preview: Edge, Retro;
    picture_in_picture: Edge, Retro;
    seam: Edge, Retro;
    seam_held: Edge, Retro;
    system_menu: Retro;
}

fn overview(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    rig.command("poise_overview");
    rig.rest();
    rig.scene()
}

/// Two windows are found, one of them by its app alone.
fn overview_typed(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    rig.command("poise_overview");
    for letter in ["t", "e", "r"] {
        rig.key(Modifiers::NONE, letter);
    }
    rig.rest();
    rig.scene()
}

/// Two windows are put away, and the mark is on one: it has a plate with words on it.
fn overview_plate(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    for title in ["notes", "music"] {
        rig.open(title, "tool");
        rig.command("move scratchpad");
    }
    rig.command("poise_overview");
    rig.rest();
    rig.key(Modifiers::NONE, "down");
    rig.key(Modifiers::NONE, "down");
    rig.rest();
    rig.scene()
}

fn overview_question(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    rig.command("poise_overview");
    ask_for_shortcuts(&mut rig);
    rig.rest();
    rig.scene()
}

/// A window hangs from the pointer, over the place where it would land.
fn overview_carry(look: LookKind) -> Shown {
    let mut rig = Rig::new(look, "");
    rig.command("workspace number 2");
    let other = rig.open("report", "writer");
    rig.command("workspace number 1");
    rig.open("main.rs", "editor");
    let carried = rig.open("shell", "term");
    rig.command("poise_overview");
    rig.rest();
    let (from, to) = (rig.middle_of(carried), rig.middle_of(other));
    rig.point(from.x, from.y);
    rig.press(false);
    for step in 1..=10 {
        let part = step as f32 / 10.0;
        rig.point(
            from.x + (to.x + 20.0 - from.x) * part,
            from.y + (to.y - from.y) * part,
        );
    }
    rig.rest();
    rig.scene()
}

fn workspace_switcher(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    rig.hold_super();
    rig.command("poise_workspace_switcher next");
    rig.rest();
    rig.scene()
}

/// The fingers are still down, a third of the way to workspace 2.
fn workspace_swipe(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    rig.swipe(-150.0);
    rig.frame(16);
    rig.scene()
}

fn window_row(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    rig.command("poise_window_switcher next stay");
    rig.rest();
    rig.scene()
}

/// A workspace and a part of a window, and the pointer is on one.
fn pins(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    rig.command("poise_pin");
    rig.command("workspace number 2");
    rig.command("poise_pin region 0.0 0.0 0.5 0.5");
    rig.command("workspace number 3");
    rig.rest();
    rig.point(SCREEN.w - 60.0, SCREEN.h - 160.0);
    rig.rest();
    rig.scene()
}

/// More errors than fit.
fn config_notice(look: LookKind) -> Shown {
    let wrong =
        "bogus 1\nbogus 2\ngaps inner lots\nbindsym Mod4+z frobnicate the windows\nbogus 3\n";
    let mut rig = Rig::new(look, wrong);
    rig.furnish();
    rig.scene()
}

/// The keys for who starts Poise for the first time.
fn welcome(look: LookKind) -> Shown {
    let keys =
        "bindsym Mod4+Return exec term\nbindsym Mod4+q kill\nbindsym Mod4+Tab poise_overview\n";
    let mut config = PoiseConfig::from_sway_config(keys);
    config.first_run = Some(String::new());
    config.appearance.look = look;
    let mut rig = Rig::with(config);
    rig.rest();
    rig.scene()
}

fn ask_for_shortcuts(rig: &mut Rig) {
    let asked = |id, name: &str, description: &str, trigger: &str| AskedShortcut {
        id: ShortcutId(id),
        name: name.into(),
        description: description.into(),
        trigger: trigger.into(),
    };
    rig.send(&Event::ShortcutsAsked {
        session: ShortcutSession(1),
        app: "org.example.Talk".into(),
        shortcuts: vec![
            asked(1, "mute", "Turn the microphone on and off", "CTRL+SHIFT+m"),
            asked(2, "talk", "Talk while it is held", ""),
        ],
    });
}

fn shortcut_question(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    ask_for_shortcuts(&mut rig);
    rig.rest();
    rig.scene()
}

/// An agent asks for one thing, and has another to ask after it.
fn agent_prompt(look: LookKind) -> Shown {
    let keys = "bindsym Mod4+Return poise_approve\nbindsym Mod4+BackSpace poise_reject\n";
    let mut rig = Rig::new(look, keys);
    rig.furnish();
    let now = rig.now_ms();
    for what in ["Close every window on workspace 2", "Lock the screen"] {
        rig.shell.ai.approval_queue.enqueue(
            "helper",
            None,
            "poise.run",
            "{}",
            what,
            None,
            Vec::new(),
            now,
            None,
            None,
            std::collections::BTreeMap::new(),
            None,
        );
    }
    rig.rest();
    rig.scene()
}

/// A tile in the hand, and the place where it would land.
fn tile_preview(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    rig.point(700.0, 400.0);
    rig.press(true);
    for x in [690.0, 600.0, 500.0, 400.0, 300.0] {
        rig.point(x, 300.0);
    }
    rig.rest();
    rig.scene()
}

fn picture_in_picture(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    rig.command("workspace number 2");
    let window = rig.shell.wm.focused_window();
    rig.command("workspace number 1");
    rig.shell.mode.toggle_clone_preview(window);
    rig.rest();
    rig.scene()
}

/// The pointer is where the edges of three tiles meet.
fn seam(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    rig.point(480.0, 270.0);
    rig.rest();
    rig.scene()
}

fn seam_held(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    rig.point(480.0, 120.0);
    rig.rest();
    rig.press(false);
    for x in [470.0, 440.0, 400.0] {
        rig.point(x, 120.0);
    }
    rig.rest();
    rig.scene()
}

fn system_menu(look: LookKind) -> Shown {
    let mut rig = Rig::desk(look);
    rig.command("poise_window_menu");
    rig.point(530.0, 340.0);
    rig.rest();
    rig.scene()
}
