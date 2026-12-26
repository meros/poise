//! Moves by a key or a command while the overview is up: what goes to another workspace or another
//! screen flies there from where it was, and what makes room for it glides. Nothing jumps.

use poise_harness::HeadlessCompositor;

use crate::overview_drag::{Box4, Desk, H, W, center, config, rect, same};

/// How far apart two boxes are: the most that one of their edges is.
fn apart(a: Box4, b: Box4) -> f64 {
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
fn film(desk: &mut Desk, change: &str, what: &[&dyn Fn(&Desk) -> Box4]) -> Vec<Vec<Box4>> {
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
