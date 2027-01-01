//! What Poise draws above all else, an agent's request and the notice about the config: hover, press
//! and scroll agree on what is on top, and nothing below it hears of the pointer.

use poise_scene::SceneOverride;

use super::*;

/// The box of a card, which is the first thing it draws.
fn first_rect(nodes: &[SceneOverride]) -> Rect {
    match nodes.first() {
        Some(SceneOverride::InjectNode { local_rect, .. }) => *local_rect,
        other => panic!("no card: {other:?}"),
    }
}

/// An agent asks for something. Where that is shown.
#[cfg(feature = "ai")]
fn ask(rig: &mut Rig) -> Rect {
    rig.shell.ai.approval_queue.enqueue(
        "eye",
        None,
        "ai.run_commands",
        "{}",
        "workspace 7",
        None,
        Vec::new(),
        0,
        None,
        None,
        std::collections::BTreeMap::new(),
        None,
    );
    rig.rest();
    first_rect(&rig.shell.approval_prompt_nodes())
}

/// The notice that HDR is off. Where that is shown.
fn notice(rig: &mut Rig) -> Rect {
    rig.shell.hdr_was_held_off(true);
    rig.rest();
    first_rect(&rig.shell.config_notice_nodes())
}

#[cfg(feature = "ai")]
fn scroll(rig: &mut Rig, at: Point) -> bool {
    rig.send(&Event::PointerAxis {
        axis: poise_shell::Axis {
            vertical: 15.0,
            ..poise_shell::Axis::default()
        },
        at,
        hit: None,
        modifiers: Modifiers::NONE,
        time_ms: 0,
    })
}

/// A point every few pixels of `rect`.
fn points(rect: Rect) -> impl Iterator<Item = Point> {
    let steps = |from: f32, len: f32| (1..(len / 4.0) as i32).map(move |i| from + 4.0 * i as f32);
    steps(rect.y, rect.h).flat_map(move |y| steps(rect.x, rect.w).map(move |x| Point::new(x, y)))
}

#[cfg(feature = "ai")]
#[test]
fn a_request_of_an_agent_takes_the_pointer_and_does_nothing() {
    for notice_too in [false, true] {
        let mut rig = Rig::new();
        rig.open();
        rig.open();
        let card = ask(&mut rig);
        if notice_too {
            notice(&mut rig);
        }
        // On the tile that has not got the focus.
        let at = Point::new(card.x + 4.0, card.center().y);
        let focused = rig.shell.wm.focused_window();
        rig.point(Point::new(1000.0, 400.0));
        assert_eq!(rig.shell.wm.focused_window(), focused);

        let motion = Event::PointerMotion {
            at,
            hit: None,
            time_ms: 0,
            to_focus: false,
        };
        rig.eng.world.set_pointer(at);
        assert!(rig.send(&motion), "a motion");
        for button in [LEFT, RIGHT] {
            rig.button(button, true, Modifiers::NONE);
            assert_eq!(rig.down.get(&button), Some(&true), "a press");
            rig.button(button, false, Modifiers::NONE);
        }
        assert!(scroll(&mut rig, at), "a scroll");
        assert_eq!(rig.shell.wm.focused_window(), focused);
        assert_eq!(rig.shell.ai.approval_queue.pending_count(), 1);
        assert!(!rig.shell.approval_prompt_nodes().is_empty());
        assert_eq!(rig.shell.config_notice_nodes().is_empty(), !notice_too);
    }
}

/// What began in an app goes on below the request, as a selection of text that is dragged.
#[cfg(feature = "ai")]
#[test]
fn what_an_app_drags_goes_on_below_a_request() {
    let mut rig = Rig::new();
    rig.open();
    rig.rest();
    rig.point(Point::new(600.0, 400.0));
    rig.button(LEFT, true, Modifiers::NONE);
    assert_eq!(rig.down.get(&LEFT), Some(&false), "the app has it");
    let at = ask(&mut rig).center();
    let motion = Event::PointerMotion {
        at,
        hit: None,
        time_ms: 0,
        to_focus: false,
    };
    rig.eng.world.set_pointer(at);
    assert!(!rig.send(&motion));
}

#[test]
fn a_picture_below_the_notice_gets_no_mark() {
    let mut rig = Rig::new();
    for workspace in ["workspace 1", "workspace 2", "workspace 3", "workspace 4"] {
        rig.command(workspace);
        rig.open();
    }
    let card = notice(&mut rig);
    rig.command(TOGGLE);
    rig.rest();
    let overview = |rig: &Rig| rig.shell.stage.overview().expect("open").marked;
    let marked = overview(&rig);
    let below = |at: &Point| {
        let overview = rig.shell.stage.overview().expect("open");
        let there = overview.at(&rig.eng.scene, *at);
        let can_be_marked = (overview.arranged.tiles.iter()).any(|t| Some(t.target) == there);
        can_be_marked && there != marked && overview.arranged.plate_at(*at).is_none()
    };
    let at = points(card).find(below).expect("a picture below it");
    rig.point(at);
    assert_eq!(overview(&rig), marked);
    // The press goes where the pointer is seen: to the notice, and the overview stays.
    rig.button(LEFT, true, Modifiers::NONE);
    rig.button(LEFT, false, Modifiers::NONE);
    assert!(rig.shell.config_notice_nodes().is_empty());
    assert!(!rig.shell.stage.on_desktop());
    rig.point(Point::new(at.x + 1.0, at.y));
    assert_ne!(overview(&rig), marked, "it is gone");
}

#[test]
fn a_title_below_the_notice_does_not_light_up() {
    let mut rig = Rig::new();
    rig.open();
    rig.command("layout tabbed");
    rig.open();
    rig.rest();
    let hovered = |rig: &Rig| rig.shell.edge().expect("the edge look").hovered_tab();
    let tabs = rig.shell.wm.visible_tab_bars()[0].tabs.clone();
    let at = tabs[0].rect.center();
    rig.point(at);
    assert!(hovered(&rig).is_some());
    let card = notice(&mut rig);
    let on_a_title = |p: &Point| tabs.iter().any(|t| t.rect.contains(*p));
    let at = points(card).find(on_a_title).expect("a title below it");
    rig.point(at);
    assert_eq!(hovered(&rig), None);
}
