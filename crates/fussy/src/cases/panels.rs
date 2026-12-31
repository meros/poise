//! What is no window: a bar, a box above everything, a wallpaper, and a launcher that takes the keys.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::{Panel, Stage};

pub static BAR: Case = Case {
    name: "layer-bar",
    group: Group::Picture,
    title: "A bar that keeps its room",
    to_do: "Nothing.",
    expect: "Windows make room for the bar, and get it back.",
    needs: &[Need::Global("zwlr_layer_shell_v1", 4)],
    changes: None,
    run: bar,
};

pub static OVERLAY: Case = Case {
    name: "layer-overlay",
    group: Group::Picture,
    title: "A box above a fullscreen window",
    to_do: "Look at the window, and say whether it is right.",
    expect: "The box is above the window that fills the screen, and can be clicked.",
    needs: &[Need::Global("zwlr_layer_shell_v1", 4)],
    changes: None,
    run: overlay,
};

pub static WALLPAPER: Case = Case {
    name: "layer-wallpaper",
    group: Group::Picture,
    title: "A wallpaper of an app",
    to_do: "Look at the window, and say whether it is right.",
    expect: "It fills the screen, behind every window and panel.",
    needs: &[Need::Global("zwlr_layer_shell_v1", 4)],
    changes: None,
    run: wallpaper,
};

pub static KEYBOARD: Case = Case {
    name: "layer-keyboard",
    group: Group::Picture,
    title: "A launcher that takes the keyboard",
    to_do: "Nothing.",
    expect: "The launcher has the keyboard while it is there, and then the window has it again.",
    needs: &[Need::Global("zwlr_layer_shell_v1", 4)],
    changes: None,
    run: keyboard,
};

const TOP: u32 = 1;
const EVERY_EDGE: u32 = 15;

fn bar(s: &mut Stage) -> Outcome {
    const HIGH: u32 = 40;
    let app = s.app("app")?;
    let window = s.window(app, "A window", "")?;
    s.settle(app)?;
    let before = s.asked_size(app, window);
    let shell = s.app("panel")?;
    let bar = s.panel(
        shell,
        &Panel {
            layer: 2,
            size: (0, HIGH),
            anchor: TOP | 4 | 8,
            room: HIGH as i32,
            keyboard: 0,
        },
    )?;
    s.show(shell, bar, "", "A bar")?;
    let (w, h) = s.size_of(shell, bar);
    s.check("It goes from one side to the other", w > before.0 / 2)?;
    s.check("It is as high as it asked", h == HIGH as i32)?;
    s.next_frame(shell, bar, "The bar is shown")?;
    if s.has_hands() {
        // Where windows are tiled.
        s.expect("The window makes room", |s| {
            s.asked_size(app, window).1 == before.1 - HIGH as i32
        })?;
    }
    s.close(shell, bar);
    s.expect("The window has its size again", |s| {
        s.asked_size(app, window) == before
    })
}

fn overlay(s: &mut Stage) -> Outcome {
    let app = s.app("video")?;
    let window = s.window_before(app, "It fills the screen", |c, w| {
        c.call(w.role, "set_fullscreen", vec![A::O(0)]);
    });
    s.show(app, window, "It fills the screen", "")?;
    let shell = s.app("panel")?;
    let overlay = s.panel(
        shell,
        &Panel {
            layer: 3,
            size: (360, 160),
            anchor: 0,
            room: 0,
            keyboard: 0,
        },
    )?;
    s.show(shell, overlay, "Above everything", "Click here.")?;
    s.next_frame(shell, overlay, "The box is shown")?;
    s.pointer(shell)?;
    s.person(
        "Click in the box called \"Above everything\".",
        |s| {
            s.point_at(shell, overlay, (180.0, 80.0))?;
            s.click();
            Ok(())
        },
        "The box gets the click",
        |s| !s.presses(shell).is_empty(),
    )?;
    s.close(shell, overlay);
    s.next_frame(app, window, "The window below goes on")
}

fn wallpaper(s: &mut Stage) -> Outcome {
    let shell = s.app("wallpaper")?;
    let wallpaper = s.panel(
        shell,
        &Panel {
            layer: 0,
            size: (0, 0),
            anchor: EVERY_EDGE,
            room: -1,
            keyboard: 0,
        },
    )?;
    s.show(shell, wallpaper, "A wallpaper", "")?;
    let (w, h) = s.size_of(shell, wallpaper);
    s.note(format!("It is {w} x {h} points"));
    s.next_frame(shell, wallpaper, "It is shown")?;
    let app = s.app("app")?;
    let window = s.window(app, "In front", "The wallpaper is behind this.")?;
    s.next_frame(app, window, "A window is shown in front of it")?;
    s.judge(app, window, "Is the wallpaper behind everything else?")
}

fn keyboard(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "A window", "")?;
    s.focus(app, window)?;
    let shell = s.app("launcher")?;
    s.keyboard(shell)?;
    let wants = |keyboard| Panel {
        layer: 3,
        size: (360, 160),
        anchor: 0,
        room: 0,
        keyboard,
    };
    let launcher = s.panel(shell, &wants(1))?;
    s.show(
        shell,
        launcher,
        "A launcher",
        "It has the keyboard for a moment.",
    )?;
    s.expect("The launcher gets the keyboard", |s| {
        s.has_focus(shell, launcher)
    })?;
    s.expect("The window does not have it", |s| !s.has_focus(app, window))?;
    s.close(shell, launcher);
    s.expect("The window has it again", |s| s.has_focus(app, window))?;
    let osd = s.panel(shell, &wants(0))?;
    s.show(shell, osd, "Only to look at", "")?;
    s.next_frame(shell, osd, "One that wants no keys is shown")?;
    s.check("The window keeps the keyboard", s.has_focus(app, window))
}
