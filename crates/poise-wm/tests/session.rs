//! Tier 1: a new Poise takes over the windows of the old one.

use poise_math::Rect;
use poise_wm::{
    LayoutEngineKind, WindowId, WmCommand, WmEvent, WmSession, WmState, parse_for_window_rule,
};

fn desk(outputs: &[&str]) -> WmState {
    let mut wm = WmState::new();
    for (i, name) in outputs.iter().enumerate() {
        wm.add_output(*name, Rect::new(1000.0 * i as f32, 0.0, 1000.0, 500.0), 1.0);
    }
    wm
}

fn run(wm: &mut WmState, line: &str) {
    let (_, results) = wm.run_commands(line);
    assert!(results.iter().all(Result::is_ok), "{line}: {results:?}");
}

/// Workspace name, output name, whether it shows.
fn places(wm: &WmState) -> Vec<(String, Option<String>, bool)> {
    let mut places: Vec<_> = wm
        .workspaces
        .values()
        .map(|w| {
            let output = w.output.and_then(|o| wm.outputs.get(&o));
            let shown = output.is_some_and(|o| o.active_workspace == w.id);
            (w.name.clone(), output.map(|o| o.name.clone()), shown)
        })
        .collect();
    places.sort();
    places
}

#[test]
fn a_session_returns_to_outputs_by_name() {
    let mut old = desk(&["A", "B"]);
    run(&mut old, "focus output B; workspace 2");
    old.open_window("two", "app");
    run(&mut old, "workspace 3");
    let (three, _) = old.open_window("three", "app");
    run(&mut old, "mark here; focus output A");
    old.open_window("one", "app");
    run(&mut old, "focus output B");

    let mut new = desk(&["B", "A"]);
    new.restore_session(old.session()).unwrap();
    new.check_invariants().unwrap();
    assert_eq!(places(&new), places(&old));
    assert_eq!(new.focused_window(), Some(three));
    assert_eq!(new.containers[&new.window_to_node[&three]].marks, ["here"]);
    // New windows do not get an id that is in use.
    let (next, _) = new.open_window("new", "app");
    assert!(!old.window_to_node.contains_key(&next));
    new.check_invariants().unwrap();
}

#[test]
fn workspaces_wait_for_a_missing_output() {
    let mut old = desk(&["A", "B"]);
    run(&mut old, "focus output B; workspace 2");
    old.open_window("two", "app");
    run(&mut old, "focus output A");

    let mut new = desk(&["A"]);
    new.restore_session(old.session()).unwrap();
    new.check_invariants().unwrap();
    let two = new.find_workspace_by_name("2").unwrap();
    assert_eq!(new.workspaces[&two].output, new.find_output_by_name("A"));

    new.add_output("B", Rect::new(1000.0, 0.0, 1000.0, 500.0), 1.0);
    new.check_invariants().unwrap();
    assert_eq!(places(&new), places(&old));
}

#[test]
fn a_session_without_outputs_waits_for_the_first_one() {
    let mut old = desk(&["A"]);
    old.open_window("one", "app");
    let mut new = WmState::new();
    new.restore_session(old.session()).unwrap();
    new.add_output("A", Rect::new(0.0, 0.0, 1000.0, 500.0), 1.0);
    new.check_invariants().unwrap();
    assert_eq!(places(&new), places(&old));
    assert_eq!(new.window_to_node.len(), 1);
}

#[test]
fn rules_do_not_run_again_for_a_window_that_returns() {
    let mut old = desk(&["A"]);
    let (window, _) = old.open_window("one", "app");
    let mut new = desk(&["A"]);
    new.set_window_rules(vec![
        parse_for_window_rule("for_window [app_id=\"app\"] floating enable").unwrap(),
    ]);
    new.restore_session(old.session()).unwrap();
    let events = new.return_window(window, "other".into(), "app".into(), Some(7));
    assert_eq!(events, [WmEvent::WindowTitleChanged { window }]);
    new.update_window_metadata(window, Some("third".into()), None);
    let node = new.window_to_node[&window];
    assert!(!new.is_floating(node), "the user had it tiled");
    assert_eq!(new.containers[&node].as_leaf().unwrap().pid, Some(7));
}

#[test]
fn a_broken_session_changes_nothing() {
    let mut old = desk(&["A"]);
    old.open_window("one", "app");
    old.open_window("two", "app");
    run(&mut old, "splitv");
    let good = old.session();
    let some = *good.containers.keys().next().unwrap();
    let breaks: [fn(&mut WmSession); 6] = [
        |s| s.containers.clear(),
        |s| s.workspaces.clear(),
        |s| s.next_node_id = 0,
        |s| s.next_window_id = 0,
        |s| s.focused_node = Some(poise_wm::NodeId(999)),
        |s| s.scratchpad.push(poise_wm::NodeId(999)),
    ];
    for (i, change) in breaks.iter().enumerate() {
        let mut bad = good.clone();
        change(&mut bad);
        let mut new = desk(&["A"]);
        let before = new.session();
        assert!(new.restore_session(bad).is_err(), "break {i}");
        assert_eq!(new.session(), before);
    }
    let mut bad = good;
    for container in bad.containers.values_mut() {
        container.parent = Some(some);
    }
    assert!(desk(&["A"]).restore_session(bad).is_err());
}

#[test]
fn closing_what_did_not_return_moves_the_focus() {
    let mut old = desk(&["A"]);
    let (one, _) = old.open_window("one", "app");
    let (two, _) = old.open_window("two", "app");
    assert_eq!(old.focused_window(), Some(two));
    let mut new = desk(&["A"]);
    new.restore_session(old.session()).unwrap();
    new.close_window(two);
    assert_eq!(new.focused_window(), Some(one));
    new.apply(WmCommand::FocusWindow(WindowId(99)));
    new.check_invariants().unwrap();
}

#[test]
fn what_was_set_on_windows_and_workspaces_returns() {
    let mut old = desk(&["A"]);
    let (one, _) = old.open_window("one", "app");
    old.open_window("two", "app");
    for line in [
        "[title=one] blur disable, shadows disable, poise_window_scale 0.5",
        "poise_engine master-stack",
        "workspace_transform current 0.8 0.5 -100 0",
    ] {
        run(&mut old, line);
    }
    let mut new = desk(&["A"]);
    new.restore_session(old.session()).unwrap();
    let node = old.window_to_node[&one];
    let window = new.containers[&node].as_leaf().unwrap();
    assert_eq!((window.blur, window.shadows), (Some(false), Some(false)));
    assert_eq!(window.view_scale, 0.5);
    let ws = new.active_workspace_id().unwrap();
    assert_eq!(
        new.workspaces[&ws].layout_engine,
        LayoutEngineKind::MasterStack
    );

    // The transform is where it was going, and the next command still counts as a new one.
    let transform = new.workspace_transforms[&ws];
    assert!(transform.active);
    assert_eq!(
        (transform.scale, transform.alpha, transform.dx),
        (0.8, 0.5, -100.0)
    );
    run(&mut new, "workspace_transform current 1 1 0 0");
    assert!(new.workspace_transforms[&ws].revision > transform.revision);
}

/// Before 0.9 an agent could have workspaces of its own, without an output and with a size of
/// their own. They come back as ordinary workspaces, and their windows with them.
#[test]
fn an_agents_workspace_of_an_older_poise_becomes_an_ordinary_one() {
    let mut old = desk(&["A"]);
    let (user, _) = old.open_window("user", "app");
    run(&mut old, "workspace claude");
    let (one, _) = old.open_window("one", "app");
    let (two, _) = old.open_window("two", "app");
    run(&mut old, "floating enable; workspace 1");
    let claude = old.find_workspace_by_name("claude").unwrap();
    // What 0.8 wrote for `create_agent_workspace`, and for a workspace of the user.
    let mut json = serde_json::to_value(old.session()).unwrap();
    for (id, workspace) in json["workspaces"].as_object_mut().unwrap() {
        workspace["kind"] = serde_json::json!({ "kind": "user" });
        if *id == claude.raw().to_string() {
            workspace["output"] = serde_json::Value::Null;
            workspace["kind"] = serde_json::json!({
                "kind": "agent",
                "owner": "claude",
                "logical_size": { "w": 800.0, "h": 600.0 },
            });
        }
    }
    let read: WmSession = serde_json::from_value(json).unwrap();

    let mut new = desk(&["A"]);
    new.restore_session(read).unwrap();
    new.check_invariants().unwrap();
    assert_eq!(places(&new), places(&old));
    assert_eq!(new.focused_window(), Some(user));
    run(&mut new, "workspace claude");
    for window in [one, two] {
        assert_eq!(new.window_workspace(window), Some(claude));
        assert!(new.is_window_visible(window));
    }
}
