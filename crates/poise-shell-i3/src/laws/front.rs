//! A floating window that the pointer moves or resizes comes to the front and stays there, whatever
//! began the drag.

use poise_ipc::{IpcMessage, IpcRouter, IpcSessionInfo, MessageType};
use poise_wm::{NodeId, WmCommand};

use super::*;

const NONE: Modifiers = Modifiers::NONE;

/// Two floating windows beside each other, and the first is behind the second, which has the focus.
fn two(look: LookKind) -> (Rig, WindowId, WindowId) {
    let mut rig = Rig::with(look);
    for config in [&mut rig.shell.file, &mut rig.shell.config] {
        config.focus_follows_mouse = poise_config::FocusFollowsMouse::No;
    }
    let (back, front) = (rig.open(), rig.open());
    for (window, x) in [(back, 100), (front, 700)] {
        rig.shell.wm.apply(WmCommand::FocusWindow(window));
        run(
            &mut rig,
            &format!("floating enable, resize set 400 300, move position {x} 200"),
        );
    }
    rig.rest();
    assert_eq!(order(&mut rig), [back, front]);
    (rig, back, front)
}

fn run(rig: &mut Rig, commands: &str) {
    let (_, results) = rig.shell.wm.run_commands(commands);
    assert!(results.iter().all(Result::is_ok), "{commands}: {results:?}");
}

/// The floating windows of the focused workspace from the back to the front, as IPC tells it.
fn told(rig: &mut Rig) -> Vec<WindowId> {
    fn floats(node: &serde_json::Value, all: &mut Vec<u64>) {
        for child in node["floating_nodes"].as_array().into_iter().flatten() {
            all.extend(child["id"].as_u64());
        }
        for child in node["nodes"].as_array().into_iter().flatten() {
            floats(child, all);
        }
    }
    let msg = IpcMessage::new(MessageType::GetTree, Vec::new());
    let out = IpcRouter::handle_message(&msg, &mut rig.shell.wm, &IpcSessionInfo::default())
        .expect("get_tree");
    let tree: serde_json::Value = serde_json::from_slice(&out.reply.payload).expect("json");
    let mut all = Vec::new();
    floats(&tree, &mut all);
    let wm = &rig.shell.wm;
    let has = |n: NodeId, id| poise_ipc::types::node_ipc_id(wm, n) == id;
    let window = |id| {
        let mut nodes = wm.window_to_node.iter();
        nodes.find(|(_, n)| has(**n, id)).map(|(w, _)| *w)
    };
    all.into_iter().filter_map(window).collect()
}

/// The floating windows from the back to the front, as they are drawn.
fn order(rig: &mut Rig) -> Vec<WindowId> {
    let desktop = rig.shell.current_desktop(&rig.eng.world);
    let drawn: Vec<WindowId> = desktop.placements().map(|p| p.window).collect();
    let wm = &rig.shell.wm;
    let floats = |w: &WindowId| wm.is_floating(wm.window_to_node[w]);
    drawn.into_iter().filter(floats).collect()
}

fn outer(rig: &Rig, window: WindowId) -> Rect {
    rig.shell.wm.window_rect(window).expect("placed")
}

/// The pointer has `back`, goes on and lets go: the order is the same from the start on.
fn stays_in_front(rig: &mut Rig, (back, front): (WindowId, WindowId), end: impl Fn(&mut Rig)) {
    assert!(
        matches!(rig.shell.owner, Owner::Carry(c) if c.window == back),
        "{:?}",
        rig.shell.owner
    );
    let now = [front, back];
    assert_eq!(order(rig), now, "at the start");
    assert_eq!(told(rig), now, "IPC at the start");
    let was = outer(rig, back);
    let at = rig.eng.world.seat().pointer;
    rig.point(Point::new(at.x + 30.0, at.y + 30.0));
    assert_ne!(outer(rig, back), was, "it goes along");
    assert_eq!(order(rig), now, "held");
    end(rig);
    rig.rest();
    assert!(!matches!(rig.shell.owner, Owner::Carry(_)));
    assert_eq!(order(rig), now, "let go");
    assert_eq!(told(rig), now, "IPC");
}

#[test]
fn with_the_modifier() {
    for button in [LEFT, RIGHT] {
        let (mut rig, back, front) = two(LookKind::Edge);
        let steps = rig.shell.wm.history.undo_depth();
        rig.point(outer(&rig, back).center());
        rig.button(button, true, SUPER);
        assert_eq!(rig.shell.wm.focused_window(), Some(back), "as in sway");
        stays_in_front(&mut rig, (back, front), |rig| {
            rig.button(button, false, SUPER);
        });
        let now = rig.shell.wm.history.undo_depth();
        assert_eq!(now, steps, "no step to undo");
    }
}

#[test]
fn by_its_title_bar_and_its_edge() {
    for look in [LookKind::Edge, LookKind::Retro] {
        for edge in [false, true] {
            let (mut rig, back, front) = two(look);
            let r = outer(&rig, back);
            let at = if edge {
                Point::new(r.right() + 1.0, r.bottom() + 1.0)
            } else {
                Point::new(r.center().x, r.y + 12.0)
            };
            // In `retro` the edge is the frame, and not a strip around it.
            let at = if edge && look == LookKind::Retro {
                Point::new(r.right() - 1.0, r.bottom() - 1.0)
            } else {
                at
            };
            rig.point(at);
            rig.button(LEFT, true, NONE);
            assert_eq!(rig.shell.wm.focused_window(), Some(back));
            stays_in_front(&mut rig, (back, front), |rig| {
                rig.button(LEFT, false, NONE);
            });
        }
    }
}

/// From a menu of the app, say: nothing was pressed on the window.
#[test]
fn when_its_app_asks() {
    let edges = poise_shell::Edges {
        right: true,
        bottom: true,
        ..poise_shell::Edges::NONE
    };
    for request in [Request::Move, Request::Resize { edges }] {
        let (mut rig, back, front) = two(LookKind::Edge);
        rig.point(outer(&rig, back).center());
        rig.send(&Event::Request {
            window: back,
            request,
        });
        stays_in_front(&mut rig, (back, front), |rig| {
            rig.button(LEFT, true, NONE);
            rig.button(LEFT, false, NONE);
        });
    }
}

/// `Move` and `Size` of the system menu: until the next click.
#[test]
fn without_a_button() {
    for edge in [None, Some(poise_desktop::ResizeEdge::BottomRight.into())] {
        let (mut rig, back, front) = two(LookKind::Edge);
        rig.point(outer(&rig, back).center());
        let mut fx = Effects::new();
        rig.shell.focus_and_drag(&mut rig.eng, back, edge, &mut fx);
        stays_in_front(&mut rig, (back, front), |rig| {
            rig.button(LEFT, true, NONE);
            rig.button(LEFT, false, NONE);
        });
    }
}

#[test]
fn when_a_drag_of_its_app_carries_it() {
    for dropped in [true, false] {
        let (mut rig, back, front) = two(LookKind::Edge);
        rig.point(outer(&rig, back).center());
        rig.app_drag = Some(back);
        rig.see_grab();
        rig.send(&Event::Request {
            window: back,
            request: Request::Carry {
                held: Point::new(60.0, 10.0),
            },
        });
        stays_in_front(&mut rig, (back, front), |rig| rig.end_app_drag(dropped));
    }
}

/// Escape puts it back where it was, in front.
#[test]
fn escape_gives_the_place_back_and_not_the_order() {
    let (mut rig, back, front) = two(LookKind::Edge);
    let was = outer(&rig, back);
    rig.point(was.center());
    rig.button(LEFT, true, SUPER);
    stays_in_front(&mut rig, (back, front), |rig| {
        rig.key(NONE, "Escape");
        rig.button(LEFT, false, SUPER);
    });
    assert_eq!(outer(&rig, back), was);
}

/// A press that goes nowhere raises it too, as in sway.
#[test]
fn a_press_alone_is_enough() {
    let (mut rig, back, front) = two(LookKind::Edge);
    rig.point(outer(&rig, back).center());
    rig.button(LEFT, true, SUPER);
    rig.button(LEFT, false, SUPER);
    assert_eq!(order(&mut rig), [front, back]);
}

/// What is pressed in a group is focused when it moves, and the group as a whole when it is resized.
#[test]
fn a_group_comes_whole_with_the_focus_of_sway() {
    for button in [LEFT, RIGHT] {
        let (mut rig, back, front) = two(LookKind::Edge);
        rig.shell.wm.apply(WmCommand::FocusWindow(back));
        run(&mut rig, "floating disable, splith");
        let other = rig.open();
        run(
            &mut rig,
            "focus parent, floating enable, resize set 500 300, move position 100 200",
        );
        rig.shell.wm.apply(WmCommand::FocusWindow(front));
        rig.shell.wm.raise_window(front);
        rig.rest();
        let wm = &rig.shell.wm;
        let group = wm.toplevel(wm.window_to_node[&back]);
        assert_eq!(group, wm.toplevel(wm.window_to_node[&other]));
        assert!(wm.is_floating(group));
        rig.point(outer(&rig, back).center());
        rig.button(button, true, SUPER);
        let focused = rig.shell.wm.focused_node;
        let window = rig.shell.wm.window_to_node[&back];
        let wanted = if button == LEFT { window } else { group };
        assert_eq!(focused, Some(wanted));
        rig.point(Point::new(300.0, 400.0));
        rig.button(button, false, SUPER);
        rig.rest();
        let ws = rig.shell.wm.active_workspace_id().expect("a workspace");
        let floating = &rig.shell.wm.workspaces[&ws].floating;
        assert_eq!(floating.last(), Some(&group));
    }
}
