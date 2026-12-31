//! A picture of its own for the task bar and the window list.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "window-icon",
    group: Group::Windows,
    title: "A picture for the task bar",
    to_do: "Look for the window in the task bar and in the window list.",
    expect: "It has a yellow disc as its picture.",
    needs: &[Need::Global("xdg_toplevel_icon_manager_v1", 1)],
    changes: None,
    run,
};

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let manager = s.global(app, "xdg_toplevel_icon_manager_v1")?;
    let window = s.window(app, "A yellow disc", "Look at the task bar.")?;
    let icon = s[app].call(manager, "create_icon", vec![]);
    for size in [32, 64, 128] {
        let buffer = s[app].buffer_of(size, size, &disc(size));
        s[app].call(icon, "add_buffer", vec![A::O(buffer), A::I(1)]);
    }
    s[app].call(manager, "set_icon", vec![A::O(window.role), A::O(icon)]);
    s[app].call(window.surface, "commit", vec![]);
    s.settle(app)?;
    s.check("The picture is accepted", true)?;
    s.judge(app, window, "Does the task bar show a yellow disc?")
}

fn disc(size: i32) -> Vec<u32> {
    let middle = f64::from(size - 1) / 2.0;
    let at = |i: i32| {
        let (x, y) = (f64::from(i % size) - middle, f64::from(i / size) - middle);
        if x.hypot(y) <= middle { 0xffff_d040 } else { 0 }
    };
    (0..size * size).map(at).collect()
}
