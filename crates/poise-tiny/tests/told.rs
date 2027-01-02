//! Tiny tells the apps what Poise tells them: the same lists, for the protocols that it offers. What depends on
//! where a window manager puts windows is not in them.

use std::cell::Cell;

use fussy::client::RawClient;

use crate::support::Desk;

#[path = "../../poise-harness/tests/told/copies.rs"]
#[allow(dead_code)]
mod copies;
#[path = "../../poise-harness/tests/told/shell.rs"]
#[allow(dead_code)]
mod shell;

/// The windows of the script lie one above the other, a bit further right and down each. These are places
/// where the one in the middle and the first can be seen.
struct Copies {
    desk: Desk,
    next: Cell<[(i32, i32); 2]>,
}

impl copies::Desk for Copies {
    fn connect(&self) -> RawClient {
        self.desk.app()
    }

    fn focus_back(&self) {
        let [now, next] = self.next.get();
        self.next.set([next, now]);
        self.desk.point(now.0, now.1);
    }

    fn settled(&self) {}
}

#[test]
fn a_menu() {
    let desk = Desk::new();
    let heard = shell::menu(desk.app());
    assert_eq!(heard, shell::told("menu"));
}

/// A mistake is two lines: what it is, and how it ends. Those with panels are left out.
#[test]
fn mistakes() {
    let desk = Desk::new();
    let heard = shell::mistakes(&|| desk.app());
    let told = shell::told("mistakes");
    let told: Vec<_> = told.lines().collect();
    let told = told.chunks(2).filter(|case| !shell::with_a_panel(case[0]));
    let told: Vec<_> = told.flatten().copied().collect();
    assert_eq!(heard.lines().collect::<Vec<_>>(), told);
}

/// But for the pointer, which is where the keyboard is.
#[test]
fn copies() {
    let without_pointer = |list: String| {
        let lines = list.lines().filter(|line| !line.contains(": pointer."));
        lines.map(str::to_owned).collect::<Vec<_>>()
    };
    for (global, version, list) in [
        (copies::CLIPBOARD, 3, "clipboard"),
        (copies::PRIMARY, 1, "primary"),
    ] {
        let desk = Copies {
            desk: Desk::new(),
            next: Cell::new([(60, 60), (10, 10)]),
        };
        // In all three.
        desk.desk.point(100, 90);
        let heard = copies::copies(&desk, global, version);
        assert_eq!(without_pointer(heard), without_pointer(shell::told(list)));
    }
}
