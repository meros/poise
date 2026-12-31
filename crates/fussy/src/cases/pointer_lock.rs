//! A 3D game: it holds the pointer, and hears only how far the mouse moved.

use std::time::Duration;

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "pointer-lock",
    group: Group::Input,
    title: "Hold the pointer",
    to_do: "Click in the window, then move the mouse for a moment.",
    expect: "The pointer stands still and cannot be seen while the window hears each move. Then it is free again.",
    needs: &[
        Need::Global("zwp_pointer_constraints_v1", 1),
        Need::Global("zwp_relative_pointer_manager_v1", 1),
    ],
    changes: None,
    run,
};

/// Held until any window has the lock again after it lost it.
const PERSISTENT: u32 = 2;
const FAR: f64 = 200.0;

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("game")?;
    let pointer = s.pointer(app)?;
    let window = s.window(app, "A game", "Click here. Then move the mouse.")?;
    s.person(
        "Click in the window.",
        |s| {
            s.point_at(app, window, (100.0, 80.0))?;
            s.click();
            Ok(())
        },
        "The click arrives",
        |s| s[app].count(pointer, "button") > 0,
    )?;

    let relative = s.global(app, "zwp_relative_pointer_manager_v1")?;
    let moves = s[app].call(relative, "get_relative_pointer", vec![A::O(pointer)]);
    let constraints = s.global(app, "zwp_pointer_constraints_v1")?;
    let held = vec![
        A::O(window.surface),
        A::O(pointer),
        A::O(0),
        A::U(PERSISTENT),
    ];
    let lock = s[app].call(constraints, "lock_pointer", held);
    // A game hides the pointer.
    let enter = s[app].of(pointer, "enter").last().map_or(0, |e| e.word(0));
    let hidden = vec![A::U(enter), A::O(0), A::I(0), A::I(0)];
    s[app].call(pointer, "set_cursor", hidden);
    s.expect("The pointer is held", |s| s[app].count(lock, "locked") > 0)?;

    let still = s[app].count(pointer, "motion");
    let moved = move |s: &Stage| -> f64 {
        let fixed = |w: u32| f64::from(w as i32) / 256.0;
        s[app]
            .of(moves, "relative_motion")
            .map(|e| fixed(e.word(2)).hypot(fixed(e.word(3))))
            .sum()
    };
    s.write(
        window,
        "The pointer is held. Move the mouse: it comes free after a moment.",
    );
    s.person(
        "Move the mouse.",
        |s| {
            for _ in 0..30 {
                s.push_pointer(10.0, 4.0);
            }
            Ok(())
        },
        "Each move arrives as a distance",
        |s| moved(s) > FAR,
    )?;
    s.check(
        "The pointer stood still",
        s[app].count(pointer, "motion") == still,
    )?;

    // Where the pointer should come back, which a compositor may ignore.
    let hint = vec![A::F(40.0), A::F(60.0)];
    s[app].call(lock, "set_cursor_position_hint", hint);
    s[app].call(window.surface, "commit", vec![]);
    s[app].call(lock, "destroy", vec![]);
    s.settle(app)?;
    s.write(window, "The pointer is free. Move it once more.");
    s.person(
        "Move the mouse once more.",
        |s| {
            s.push_pointer(3.0, 0.0);
            Ok(())
        },
        "The pointer moves again",
        |s| s[app].count(pointer, "motion") > still,
    )?;
    if s.has_hands() {
        s.pump_until(Duration::ZERO, |_| true)?;
        let at = s.pointer_at(app);
        let near = at.is_some_and(|(_, x, y)| (x - 40.0).abs() < 8.0 && (y - 60.0).abs() < 8.0);
        s.note(if near {
            "It came back where the game asked for"
        } else {
            "It came back where it was, not where the game asked for"
        });
    }
    Ok(())
}
