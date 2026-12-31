//! A clipboard history: it reads all that is copied, and copies itself, without a window.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;
use crate::transfer::{hand_over, offers, types};

pub static CASE: Case = Case {
    name: "clipboard-manager",
    group: Group::Clipboard,
    title: "A clipboard history without a window",
    to_do: "Click in the window when you are asked.",
    expect: "It reads what an app copies, and an app can paste what it puts there.",
    needs: &[
        Need::Global("wl_data_device_manager", 3),
        Need::Global("ext_data_control_manager_v1", 1),
    ],
    changes: Some("It replaces what you have copied."),
    run,
};

const TEXT: &str = "text/plain;charset=utf-8";

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "An app", "Click here when you are asked.")?;
    s.focus(app, window)?;
    let pointer = s.pointer(app)?;
    let seat = s.global(app, "wl_seat")?;
    let devices = s.global(app, "wl_data_device_manager")?;
    let device = s[app].call(devices, "get_data_device", vec![A::O(seat)]);

    // The second is older, and still what most programs use.
    for name in [
        "ext_data_control_manager_v1",
        "zwlr_data_control_manager_v1",
    ] {
        if !s[app].globals.contains_key(name) {
            s.note(format!("Not offered here: {name}"));
            continue;
        }
        s.note(format!("With {name}"));
        let history = s.app("history")?;
        let seat = s.global(history, "wl_seat")?;
        let manager = s.global(history, name)?;
        let control = s[history].call(manager, "get_data_device", vec![A::O(seat)]);

        let mime = format!("application/x-{name}");
        let source = s[history].call(manager, "create_data_source", vec![]);
        offers(s, history, source, &[TEXT, &mime]);
        s[history].call(control, "set_selection", vec![A::O(source)]);
        s.expect("The app hears what the history put there", |s| {
            let last = s[app].of(device, "selection").last();
            last.is_some_and(|e| types(s, app, e.word(0)) == [TEXT, &*mime])
        })?;
        let last = s[app].of(device, "selection").last();
        let offer = last.map_or(0, |e| e.word(0));
        let old = b"from yesterday";
        let got = hand_over(s, (app, offer), (history, source), TEXT, old)?;
        s.check("The app can paste it", got == old)?;

        // Sway takes only what somebody did after the history was there.
        let before = s[app].count(pointer, "button");
        s.person(
            "Click in the window called \"An app\".",
            |s| {
                s.point_at(app, window, (60.0, 120.0))?;
                s.click();
                Ok(())
            },
            "The click arrives",
            |s| s[app].count(pointer, "button") >= before + 2,
        )?;
        let serial = s[app].of(pointer, "button").last();
        let serial = serial.map_or(0, |e| e.word(0));
        let copied = s[app].call(devices, "create_data_source", vec![]);
        offers(s, app, copied, &[TEXT]);
        s[app].call(device, "set_selection", vec![A::O(copied), A::U(serial)]);
        s.expect("The history hears that the app copied", |s| {
            let last = s[history].of(control, "selection").last();
            last.is_some_and(|e| types(s, history, e.word(0)) == [TEXT])
        })?;
        s.expect("What it had put there is over", |s| {
            s[history].count(source, "cancelled") > 0
        })?;
        let last = s[history].of(control, "selection").last();
        let offer = last.map_or(0, |e| e.word(0));
        let got = hand_over(s, (history, offer), (app, copied), TEXT, b"new")?;
        s.check("It can read it without a window", got == b"new")?;
    }
    Ok(())
}
