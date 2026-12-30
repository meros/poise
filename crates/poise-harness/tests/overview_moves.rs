//! Moves by a key or a command while the overview is up: what goes to another workspace or another
//! screen flies there from where it was, and what makes room for it glides. Nothing jumps.

use poise_harness::HeadlessCompositor;

use crate::overview_drag::{Box4, Desk, H, W, center, config, rect, same};

/// How far apart two boxes are: the most that one of their edges is.
pub fn apart(a: Box4, b: Box4) -> f64 {
    let edges = |r: Box4| [r[0], r[1], r[0] + r[2], r[1] + r[3]];
    let (a, b) = (edges(a), edges(b));
    (0..4).map(|i| (a[i] - b[i]).abs()).fold(0.0, f64::max)
}

/// Where the text `text` is drawn: a name below a picture, or the title of a tab.
fn text(desk: &Desk, text: &str) -> Box4 {
    let state = desk.look();
    let all = state["texts"].as_array().expect("texts");
    let found = all.iter().find(|t| t[0] == text);
    rect(&found.unwrap_or_else(|| panic!("{text} is drawn: {state}"))[1])
}

/// Do `change`, let the clients draw what they were told, and return where each of `what` was
/// before and in each frame after. Each has to go all the way in small steps.
pub fn film(desk: &mut Desk, change: &str, what: &[&dyn Fn(&Desk) -> Box4]) -> Vec<Vec<Box4>> {
    let all = |desk: &Desk| what.iter().map(|at| at(desk)).collect::<Vec<_>>();
    let mut frames = vec![all(desk)];
    desk.run(change);
    frames.push(all(desk));
    desk.draw();
    for _ in 0..90 {
        desk.comp.tick_ms(8.0);
        frames.push(all(desk));
    }
    desk.settle();
    frames.push(all(desk));
    let (first, last) = (&frames[0], &frames[frames.len() - 1]);
    for i in 0..what.len() {
        let way = apart(first[i], last[i]);
        for (at, pair) in frames.windows(2).enumerate() {
            let step = apart(pair[0][i], pair[1][i]);
            assert!(
                step <= way * 0.25 + 2.0,
                "{change}: {i} in frame {at} goes {step} of {way}: {:?} to {:?}",
                pair[0][i],
                pair[1][i]
            );
        }
    }
    frames
}

#[test]
fn a_window_flies_to_another_workspace() {
    let mut desk = Desk::one_screen();
    let (a, b) = (desk.open("a"), desk.open("b"));
    desk.run("workspace 2");
    let c = desk.open("c");
    desk.run("workspace 1");
    desk.overview();

    let moves = "[title=^b$] move container to workspace 2";
    let what: [&dyn Fn(&Desk) -> Box4; 3] = [&|d| d.drawn(b), &|d| d.drawn(a), &|d| d.drawn(c)];
    let frames = film(&mut desk, moves, &what);
    assert!(apart(frames[0][0], frames[frames.len() - 1][0]) > 100.0);
    let inside = desk.picture("2").expect("its picture");
    let (x, y) = center(desk.drawn(b));
    assert!(x > inside[0] && x < inside[0] + inside[2]);
    assert!(y > inside[1] && y < inside[1] + inside[3]);
    same(desk.drawn(a), desk.picture("1").expect("a has it alone"));
}

/// The new workspace comes between two others: they make room, and their names go along.
#[test]
fn pictures_and_their_names_make_room_together() {
    let mut desk = Desk::one_screen();
    let (_, b) = (desk.open("a"), desk.open("b"));
    desk.run("workspace 9");
    let c = desk.open("c");
    desk.run("workspace 1");
    desk.run("poise_workspace_title 9 Mail");
    desk.overview();

    let moves = "[title=^b$] move container to workspace 5";
    let what: [&dyn Fn(&Desk) -> Box4; 3] =
        [&|d| d.drawn(b), &|d| d.drawn(c), &|d| text(d, "Mail")];
    let frames = film(&mut desk, moves, &what);
    let left = |frame: &Vec<Box4>| frame[2][0] - frame[1][0];
    let rest = left(&frames[0]);
    assert!(apart(frames[0][1], frames[frames.len() - 1][1]) > 50.0);
    for (at, frame) in frames.iter().enumerate() {
        let now = left(frame);
        assert!((now - rest).abs() < 2.0, "frame {at}: {rest} to {now}");
    }
}

/// And when the last window of a workspace goes, the others close the hole.
#[test]
fn the_last_window_of_a_workspace_flies_too() {
    let mut desk = Desk::one_screen();
    desk.open("a");
    desk.run("workspace 2");
    let b = desk.open("b");
    desk.run("workspace 3");
    let c = desk.open("c");
    desk.run("workspace 1");
    desk.overview();

    let moves = "[title=^b$] move container to workspace 3";
    let what: [&dyn Fn(&Desk) -> Box4; 2] = [&|d| d.drawn(b), &|d| d.drawn(c)];
    film(&mut desk, moves, &what);
    assert_eq!(desk.workspaces(), ["1", "3"]);
}

/// All of a workspace goes to the other screen as one piece.
#[test]
fn a_workspace_flies_to_another_screen() {
    let comp = HeadlessCompositor::start_with_two_outputs(W as u32, H as u32, config());
    let mut desk = Desk::new(comp);
    desk.open("a");
    desk.run("workspace 5");
    let (b, c) = (desk.open("b"), desk.open("c"));
    desk.overview();

    let what: [&dyn Fn(&Desk) -> Box4; 2] = [&|d| d.drawn(b), &|d| d.drawn(c)];
    let frames = film(&mut desk, "move workspace to output HEADLESS-2", &what);
    assert!(desk.active());
    assert!(desk.drawn(b)[0] > W && desk.drawn(c)[0] > W);
    for (at, frame) in frames.iter().enumerate() {
        let gap = frame[1][0] - (frame[0][0] + frame[0][2]);
        assert!(gap.abs() < 2.0, "frame {at}: they are {gap} apart");
    }
}

/// The titles of tabs stay on their windows.
#[test]
fn tabs_fly_with_their_titles() {
    let mut desk = Desk::one_screen();
    desk.open("a");
    desk.run("workspace 2");
    desk.open("left");
    desk.run("layout tabbed");
    let right = desk.open("right");
    desk.run("workspace 1");
    desk.overview();

    let moves = "[title=^right$] focus; focus parent; move container to workspace 1";
    let what: [&dyn Fn(&Desk) -> Box4; 2] = [&|d| d.drawn(right), &|d| text(d, "right")];
    let frames = film(&mut desk, moves, &what);
    assert!(apart(frames[0][0], frames[frames.len() - 1][0]) > 100.0);
}

/// Moved on before it is there, it goes on from where it is.
#[test]
fn a_flight_can_change_its_mind() {
    let mut desk = Desk::one_screen();
    let (_, b) = (desk.open("a"), desk.open("b"));
    for name in ["2", "3"] {
        desk.run(&format!("workspace {name}"));
        desk.open(name);
    }
    desk.run("workspace 1");
    desk.overview();
    // In the middle of its way, and at every moment around its end.
    for frames in [8, 40, 50, 60, 70, 80] {
        for name in ["2", "3"] {
            desk.run(&format!("[title=^b$] move container to workspace {name}"));
            desk.draw();
            for _ in 0..frames {
                desk.comp.tick_ms(8.0);
            }
        }
        let moves = "[title=^b$] move container to workspace 1";
        film(&mut desk, moves, &[&|d| d.drawn(b)]);
        let (x, y) = center(desk.drawn(b));
        let inside = desk.picture("1").expect("its picture");
        assert!(x > inside[0] && x < inside[0] + inside[2]);
        assert!(y > inside[1] && y < inside[1] + inside[3]);
    }
}

const SUPER: u32 = 125;
const SHIFT: u32 = 42;
const UP: u32 = 103;
const LEFT: u32 = 105;
const RIGHT: u32 = 106;
const DOWN: u32 = 108;

/// The arrow `code`, or the key that the default config has for `move` in that direction.
fn arrow(desk: &mut Desk, code: u32, moves: bool) {
    let held: &[u32] = if moves { &[SUPER, SHIFT] } else { &[] };
    press(desk, code, held);
}

/// The arrow `code`, or with `held` down the letter that the default config has for it.
fn press(desk: &mut Desk, code: u32, held: &[u32]) {
    let key = |code: u32, down: u8| desk.run(&format!("poise_key {code} {down}"));
    // H, J, K and L.
    let letter = [(LEFT, 35), (DOWN, 36), (UP, 37), (RIGHT, 38)];
    let code = letter
        .into_iter()
        .find(|(arrow, _)| !held.is_empty() && *arrow == code)
        .map_or(code, |(_, letter)| letter);
    held.iter().for_each(|h| key(*h, 1));
    key(code, 1);
    key(code, 0);
    held.iter().rev().for_each(|h| key(*h, 0));
    desk.settle();
}

/// The workspace in whose picture `id` is.
fn home(desk: &Desk, id: u64) -> String {
    let (x, y) = center(desk.drawn(id));
    let inside = |name: &String| {
        let p = desk.picture(name).expect("its picture");
        x > p[0] && x < p[0] + p[2] && y > p[1] && y < p[1] + p[3]
    };
    let found = desk.workspaces().into_iter().find(inside);
    found.unwrap_or_else(|| panic!("{id} is in a picture: {}", desk.look()))
}

fn marked(desk: &Desk) -> Option<u64> {
    desk.look()["marked"].as_u64()
}

fn two_screens() -> Desk {
    Desk::new(HeadlessCompositor::start_with_two_outputs(
        W as u32,
        H as u32,
        config(),
    ))
}

/// `move right` goes on from workspace to workspace as they are shown, to the next screen only
/// after the last, and `move left` the same way back. The user stays where they are.
#[test]
fn a_move_goes_through_the_workspaces_and_then_to_the_next_screen() {
    let mut desk = two_screens();
    for name in ["2", "3"] {
        desk.run(&format!("workspace {name}"));
        desk.open(name);
    }
    desk.run("workspace 1");
    let (a, b) = (desk.open("a"), desk.open("b"));
    // The other screen shows its last one: that is not where a move gets to first.
    desk.run("focus output HEADLESS-2");
    for name in ["7", "8"] {
        desk.run(&format!("workspace {name}"));
        desk.open(name);
    }
    desk.run("workspace 1");
    desk.overview();
    assert_eq!(marked(&desk), Some(b));

    // First past its neighbour, and only then out of the workspace.
    arrow(&mut desk, LEFT, true);
    assert_eq!(home(&desk, b), "1");
    assert!(desk.drawn(b)[0] < desk.drawn(a)[0]);
    arrow(&mut desk, RIGHT, true);
    assert_eq!(home(&desk, b), "1");

    // In "2" and "3" it comes in from the left, and has to pass the window there.
    let mut seen = Vec::new();
    for _ in 0..6 {
        arrow(&mut desk, RIGHT, true);
        seen.push(home(&desk, b));
        assert_eq!((marked(&desk), desk.active()), (Some(b), true));
    }
    assert_eq!(seen, ["2", "2", "3", "3", "7", "7"]);
    assert_eq!(desk.workspace(), "1");
    assert_eq!(desk.look()["focused"].as_u64(), Some(a));
    let mut seen = Vec::new();
    for _ in 0..6 {
        arrow(&mut desk, LEFT, true);
        seen.push(home(&desk, b));
    }
    assert_eq!(seen, ["7", "3", "3", "2", "2", "1"]);
}

/// The end of the last screen is the end, and a window that lands where a screen shows it has
/// the focus.
#[test]
fn a_move_ends_at_the_last_workspace_of_the_last_screen() {
    let mut desk = two_screens();
    let a = desk.open("a");
    desk.run("focus output HEADLESS-2");
    desk.run("workspace 7");
    desk.run("focus output HEADLESS-1");
    desk.overview();
    arrow(&mut desk, RIGHT, true);
    assert_eq!((home(&desk, a), desk.workspace()), ("7".into(), "7".into()));
    assert_eq!(desk.look()["focused"].as_u64(), Some(a));
    let before = desk.workspaces();
    arrow(&mut desk, RIGHT, true);
    assert_eq!((home(&desk, a), desk.workspaces()), ("7".into(), before));
}

/// It is the marked window that moves, not the one with the focus, and with no window marked
/// nothing does.
#[test]
fn the_marked_window_moves() {
    let mut desk = Desk::one_screen();
    desk.run("workspace 2");
    let c = desk.open("c");
    desk.run("workspace 3");
    desk.open("d");
    desk.run("workspace 1");
    let a = desk.open("a");
    desk.overview();
    arrow(&mut desk, RIGHT, false);
    assert_eq!(marked(&desk), Some(c));
    arrow(&mut desk, RIGHT, true);
    assert_eq!((home(&desk, c), marked(&desk)), ("3".into(), Some(c)));
    assert_eq!((home(&desk, a), desk.workspace()), ("1".into(), "1".into()));
    assert_eq!(desk.look()["focused"].as_u64(), Some(a));

    // To the empty last place.
    for _ in 0..4 {
        arrow(&mut desk, RIGHT, false);
        arrow(&mut desk, DOWN, false);
    }
    assert_eq!(marked(&desk), None);
    let before = desk.look()["pictures"].clone();
    arrow(&mut desk, LEFT, true);
    assert_eq!((home(&desk, a), home(&desk, c)), ("1".into(), "3".into()));
    assert_eq!(desk.look()["pictures"], before);
}

/// `move down` goes to the picture below, and `move up` back.
#[test]
fn a_move_down_goes_to_the_row_below() {
    let mut desk = Desk::one_screen();
    for name in ["2", "3", "4", "5", "6"] {
        desk.run(&format!("workspace {name}"));
        desk.open(name);
    }
    desk.run("workspace 1");
    let (_, b) = (desk.open("a"), desk.open("b"));
    desk.run("layout splitv");
    desk.overview();
    let first = desk.picture("1").expect("its picture");
    let below = (desk.workspaces().into_iter()).find(|name| {
        let p = desk.picture(name).expect("its picture");
        (p[0] - first[0]).abs() < 1.0 && p[1] > first[1] + 1.0
    });
    let below = below.expect("two rows");
    arrow(&mut desk, DOWN, true);
    assert_eq!((home(&desk, b), marked(&desk)), (below.clone(), Some(b)));
    // It came in above the window there, so the next one up is back.
    arrow(&mut desk, UP, true);
    assert_eq!(home(&desk, b), "1");
}

/// A screen with a film on it has no overview: nothing goes behind the film.
#[test]
fn a_move_leaves_a_screen_with_a_film_alone() {
    let mut desk = two_screens();
    let a = desk.open("a");
    desk.run("focus output HEADLESS-2");
    desk.open("film");
    desk.run("fullscreen enable");
    desk.run("focus output HEADLESS-1");
    desk.overview();
    arrow(&mut desk, RIGHT, true);
    assert_eq!(home(&desk, a), "1");
}

/// The workspace that loses its last window is the empty last place, and a move goes past it.
#[test]
fn a_move_goes_past_the_empty_place() {
    let mut desk = two_screens();
    desk.run("workspace 2");
    desk.open("c");
    desk.run("workspace 1");
    let a = desk.open("a");
    desk.run("focus output HEADLESS-2");
    desk.run("workspace 7");
    desk.open("d");
    desk.run("focus output HEADLESS-1");
    desk.overview();
    let mut seen = Vec::new();
    for _ in 0..3 {
        arrow(&mut desk, RIGHT, true);
        seen.push(home(&desk, a));
    }
    assert_eq!(seen, ["2", "2", "7"]);
}

/// `focus <direction>` goes on from the window that a key moved, as the plain arrows do, and the
/// focus stays where the user is.
#[test]
fn focus_keys_move_the_mark_from_the_marked_window() {
    let mut desk = Desk::one_screen();
    desk.run("workspace 2");
    let c = desk.open("c");
    desk.run("workspace 1");
    let (a, b) = (desk.open("a"), desk.open("b"));
    desk.overview();
    arrow(&mut desk, RIGHT, true);
    assert_eq!((home(&desk, b), marked(&desk)), ("2".into(), Some(b)));

    // b came in on the left of c. The focus is on a, in "1".
    let mut seen = Vec::new();
    for code in [RIGHT, LEFT, LEFT] {
        press(&mut desk, code, &[SUPER]);
        seen.push(marked(&desk));
        assert_eq!(desk.look()["focused"].as_u64(), Some(a));
        assert_eq!((desk.active(), desk.workspace()), (true, "1".into()));
    }
    assert_eq!(seen, [c, b, a].map(Some));
}

/// `move workspace to output` takes the workspace of the marked window, and that window keeps the
/// mark. The direction counts from the screen that it is on.
#[test]
fn the_marked_windows_workspace_goes_to_another_screen() {
    let mut config = config();
    let keys = poise_config::sway::parse_sway_config(
        "bindsym Mod4+l move workspace to output right\nbindsym Mod4+h move workspace to output left",
    );
    config.custom_keybindings = keys.custom_keybindings;
    let comp = HeadlessCompositor::start_with_two_outputs(W as u32, H as u32, config);
    let mut desk = Desk::new(comp);
    // Not "2": without keys for workspaces the second screen starts on that one.
    desk.run("workspace 5");
    let (c, d) = (desk.open("c"), desk.open("d"));
    desk.run("workspace 1");
    let a = desk.open("a");
    desk.overview();
    arrow(&mut desk, RIGHT, false);
    assert_eq!(marked(&desk), Some(c));

    press(&mut desk, RIGHT, &[SUPER]);
    assert!(desk.drawn(c)[0] > W && desk.drawn(d)[0] > W);
    assert!(desk.drawn(a)[0] < W);
    assert_eq!((desk.active(), marked(&desk)), (true, Some(c)));
    assert_eq!(desk.workspace(), "5");

    // From the other side: the focus is on that screen now, and the marked window is not.
    for _ in 0..3 {
        arrow(&mut desk, LEFT, false);
    }
    assert_eq!(marked(&desk), Some(a));
    press(&mut desk, RIGHT, &[SUPER]);
    assert!(desk.drawn(a)[0] > W);
    assert_eq!((desk.workspace(), marked(&desk)), ("1".into(), Some(a)));
    press(&mut desk, LEFT, &[SUPER]);
    assert!(desk.drawn(a)[0] < W && desk.drawn(c)[0] > W);
    assert_eq!(marked(&desk), Some(a));

    // The empty last place is no workspace that can go.
    for _ in 0..4 {
        arrow(&mut desk, RIGHT, false);
    }
    assert_eq!(marked(&desk), None);
    let before = desk.look()["pictures"].clone();
    press(&mut desk, LEFT, &[SUPER]);
    assert_eq!(desk.look()["pictures"], before);
}

/// Screens of other sizes, with other grids on them: it goes straight there all the same, also
/// from a hidden workspace, and does not swing past its place.
#[test]
fn a_window_goes_straight_to_a_screen_of_another_size() {
    let (small, large) = ((1440, 900), (2560, 1440));
    let comp = HeadlessCompositor::start_with_unlike_outputs(small, large, config());
    let mut desk = Desk::new(comp);
    let (a, b) = (desk.open("a"), desk.open("b"));
    desk.run("focus output HEADLESS-2");
    for name in ["5", "6", "7", "8"] {
        desk.run(&format!("workspace {name}"));
        desk.open(name);
    }
    desk.run("workspace 1");
    desk.overview();
    for to in ["8", "1", "5", "1"] {
        let moves = format!("[title=^b$] move container to workspace {to}");
        let frames = film(&mut desk, &moves, &[&|d| d.drawn(b), &|d| d.drawn(a)]);
        let at = |frame: &Vec<Box4>| center(frame[0]);
        let (from, end) = (at(&frames[0]), at(&frames[frames.len() - 1]));
        let (dx, dy) = (end.0 - from.0, end.1 - from.1);
        let way = dx.hypot(dy);
        for (i, frame) in frames.iter().enumerate() {
            let (x, y) = at(frame);
            let (x, y) = (x - from.0, y - from.1);
            let along = (x * dx + y * dy) / way;
            let aside = (x * dy - y * dx) / way;
            assert!(
                aside.abs() < 3.0 && along > -3.0 && along < way * 1.05,
                "to {to}, frame {i}: {along} of {way}, {aside} aside"
            );
        }
    }
}

/// Into a workspace a window comes on the side that it comes from: going right it is the first
/// there and going left the last. It does not matter how the workspace is laid out or which of
/// its windows had the focus.
#[test]
fn a_move_comes_in_on_the_near_side() {
    for layout in [
        "layout splith",
        "layout splitv",
        // This turns the workspace itself.
        "move up",
        "poise_engine scrolling",
        "poise_engine dwindle",
        "poise_engine master-stack",
    ] {
        let mut desk = Desk::one_screen();
        let mut there = Vec::new();
        desk.run("workspace 2");
        for name in ["c", "d"] {
            there.push(desk.open(name));
            desk.run(layout);
        }
        desk.run("workspace 1");
        let x = desk.open("x");
        // It does not matter which one of them had the focus.
        for focus in ["c", "d"] {
            for (from, code) in [("1", RIGHT), ("3", LEFT)] {
                desk.run(&format!("[title=^{focus}$] focus"));
                desk.run(&format!("[title=^x$] move container to workspace {from}"));
                desk.run("[title=^x$] focus");
                desk.overview();
                assert_eq!(marked(&desk), Some(x), "{layout}");
                arrow(&mut desk, code, true);
                assert_eq!(home(&desk, x), "2", "{layout}");
                let at = desk.drawn(x);
                for other in &there {
                    let other = desk.drawn(*other);
                    let gap = if code == RIGHT {
                        other[0] - (at[0] + at[2])
                    } else {
                        at[0] - (other[0] + other[2])
                    };
                    // The last of a master-stack is the lowest of the stack.
                    let lowest =
                        layout.ends_with("stack") && code == LEFT && at[1] > other[1] + 1.0;
                    assert!(
                        gap > -2.0 || lowest,
                        "{layout}, {focus} had the focus, from {from}: {at:?} and {other:?}"
                    );
                }
                desk.run("poise_overview close");
                desk.settle();
            }
        }
    }
}

/// The titles of tabs stay on their windows between screens of other sizes too.
#[test]
fn tabs_fly_with_their_titles_to_a_screen_of_another_size() {
    let (small, large) = ((1440, 900), (2560, 1440));
    let comp = HeadlessCompositor::start_with_unlike_outputs(small, large, config());
    let mut desk = Desk::new(comp);
    desk.open("a");
    desk.run("workspace 2");
    desk.open("left");
    desk.run("layout tabbed");
    let right = desk.open("right");
    desk.run("focus output HEADLESS-2");
    for name in ["7", "8"] {
        desk.run(&format!("workspace {name}"));
        desk.open(name);
    }
    desk.overview();

    let moves = "[title=^right$] focus; focus parent; move container to workspace 7";
    let what: [&dyn Fn(&Desk) -> Box4; 2] = [&|d| d.drawn(right), &|d| text(d, "right")];
    let frames = film(&mut desk, moves, &what);
    assert!(apart(frames[0][0], frames[frames.len() - 1][0]) > 500.0);
    for (at, frame) in frames.iter().enumerate() {
        let (window, title) = (frame[0], frame[1]);
        let (x, y) = center(title);
        let above = window[1] - y;
        assert!(
            x > window[0] + window[2] / 2.0 && x < window[0] + window[2],
            "frame {at}: {title:?} is over the right half of {window:?}"
        );
        assert!(above > 0.0 && above < 40.0, "frame {at}: {above} above");
    }
}
