//! `ext_workspace_manager_v1`.

use fussy::client::{A, RawClient};
use poise_types::{OutputId, WorkspaceInfo, WorkspaceKey};
use poise_wayland::{ClientEvent, ShellEvent};

use crate::support::{Desk, orders, screen};

const ACTIVE: u32 = 1;
const URGENT: u32 = 2;
const HIDDEN: u32 = 4;

fn workspace(id: u64, name: &str, output: u64) -> WorkspaceInfo {
    WorkspaceInfo {
        id: WorkspaceKey(id),
        name: name.into(),
        num: name.parse().ok(),
        output: Some(OutputId(output)),
        shown: false,
        urgent: false,
    }
}

fn shown(mut of: WorkspaceInfo) -> WorkspaceInfo {
    of.shown = true;
    of
}

fn urgent(mut of: WorkspaceInfo) -> WorkspaceInfo {
    of.urgent = true;
    of
}

/// Two screens, with the workspaces 1 and 2 on the first and "web" on the second.
fn desk() -> Desk {
    let mut desk = Desk::new();
    desk.screens(&[screen(1), screen(2)]);
    show(&mut desk, &usual());
    desk
}

fn usual() -> [WorkspaceInfo; 3] {
    [
        urgent(workspace(3, "2", 1)),
        shown(workspace(1, "1", 1)),
        shown(workspace(2, "web", 2)),
    ]
}

fn show(desk: &mut Desk, all: &[WorkspaceInfo]) {
    desk.host.clients.show_workspaces(all);
}

fn made(app: &RawClient, list: u32, what: &str) -> Vec<u32> {
    let all = app.of(list, what).map(|e| e.word(0));
    all.filter(|o| app.count(*o, "removed") == 0).collect()
}

/// A line for each workspace: its name, its state, its place on its screen, and which group it is in.
fn seen(app: &RawClient, list: u32) -> Vec<String> {
    let groups: Vec<u32> = app.of(list, "workspace_group").map(|e| e.word(0)).collect();
    let line = |handle: u32| {
        let is_in = |group: &u32| {
            let times = |what| app.of(*group, what).filter(|e| e.word(0) == handle).count();
            times("workspace_enter") > times("workspace_leave")
        };
        let group = groups.iter().position(is_in);
        let name = app.of(handle, "name").last().expect("a name").text(0);
        let state = app.of(handle, "state").last().expect("a state").word(0);
        let place = app.of(handle, "coordinates").last().expect("a place");
        let place = place.list(0);
        format!("{name} state {state} at {place:?} in {group:?}")
    };
    made(app, list, "workspace").into_iter().map(line).collect()
}

fn named(app: &RawClient, list: u32, name: &str) -> u32 {
    let has = |h: &u32| app.of(*h, "name").last().is_some_and(|e| e.text(0) == name);
    made(app, list, "workspace")
        .into_iter()
        .find(has)
        .expect(name)
}

fn asked(all: &[u64]) -> ClientEvent {
    let all = all.iter().map(|id| WorkspaceKey(*id)).collect();
    ShellEvent::WorkspacesAsked(all).into()
}

#[test]
fn a_bar_hears_of_all_at_once() {
    let mut desk = desk();
    let mut app = desk.app();
    let outputs = app.globals["wl_output"].clone();
    let screens: Vec<u32> = (outputs.iter())
        .map(|(name, version)| app.bind("wl_output", *name, *version))
        .collect();
    let list = app.global("ext_workspace_manager_v1");
    desk.roundtrip(&mut app);
    assert_eq!(app.count(list, "done"), 1);
    let now = [
        format!("1 state {ACTIVE} at [0] in Some(0)"),
        format!("2 state {URGENT} at [1] in Some(0)"),
        format!("web state {ACTIVE} at [0] in Some(1)"),
    ];
    assert_eq!(seen(&app, list), now);
    for (group, screen) in made(&app, list, "workspace_group").into_iter().zip(screens) {
        let on: Vec<u32> = app.of(group, "output_enter").map(|e| e.word(0)).collect();
        assert_eq!(on, [screen]);
        assert_eq!(app.expect(group, "capabilities").word(0), 0);
    }
    for handle in made(&app, list, "workspace") {
        assert_eq!(app.expect(handle, "capabilities").word(0), 1);
        // It would be the same after Poise starts again, and that is not so.
        assert_eq!(app.count(handle, "id"), 0);
    }
}

#[test]
fn a_bar_hears_of_every_change_and_of_nothing_else() {
    let mut desk = desk();
    let (mut app, mut other) = (desk.app(), desk.app());
    let list = app.global("ext_workspace_manager_v1");
    let theirs = other.global("ext_workspace_manager_v1");
    desk.roundtrip(&mut app);
    desk.roundtrip(&mut other);
    let (one, web) = (named(&app, list, "1"), named(&app, list, "web"));

    // In another order they are the same.
    let mut all = usual();
    all.reverse();
    show(&mut desk, &all);
    desk.roundtrip(&mut app);
    assert_eq!(app.count(list, "done"), 1);

    // 2 is shown, "web" has a new name and is on the first screen, and 3 is new on the second.
    let mut web_now = workspace(2, "mail", 1);
    web_now.urgent = true;
    let now = [
        workspace(1, "1", 1),
        shown(workspace(3, "2", 1)),
        web_now,
        shown(workspace(4, "3", 2)),
    ];
    show(&mut desk, &now);
    let lines = [
        "1 state 0 at [0] in Some(0)".to_owned(),
        format!("2 state {ACTIVE} at [1] in Some(0)"),
        format!("mail state {URGENT} at [2] in Some(0)"),
        format!("3 state {ACTIVE} at [0] in Some(1)"),
    ];
    for (app, list) in [(&mut app, list), (&mut other, theirs)] {
        desk.roundtrip(app);
        assert_eq!(app.count(list, "done"), 2);
        assert_eq!(seen(app, list), lines);
    }
    assert_eq!(named(&app, list, "mail"), web, "it is the same one");
    assert_eq!(app.count(one, "name"), 1, "that is not new");
    assert_eq!(app.count(one, "coordinates"), 1);

    // One goes, and the other app too.
    desk.crash(other);
    show(&mut desk, &now[1..]);
    desk.roundtrip(&mut app);
    assert_eq!(app.count(one, "removed"), 1);
    assert_eq!(seen(&app, list).len(), 3);
    let groups = made(&app, list, "workspace_group");
    let left: Vec<u32> = (app.of(groups[0], "workspace_leave"))
        .map(|e| e.word(0))
        .collect();
    assert_eq!(left, [one], "it left before it went");
    app.call(one, "destroy", vec![]);
    desk.roundtrip(&mut app);
}

#[test]
fn a_bar_asks_for_a_workspace_when_it_says_that_this_is_all() {
    let mut desk = desk();
    let (mut app, mut other) = (desk.app(), desk.app());
    let list = app.global("ext_workspace_manager_v1");
    let theirs = other.global("ext_workspace_manager_v1");
    desk.roundtrip(&mut app);
    desk.roundtrip(&mut other);
    let (two, web) = (named(&app, list, "2"), named(&app, list, "web"));
    app.call(two, "activate", vec![]);
    app.call(web, "activate", vec![]);
    other.call(theirs, "commit", vec![]);
    desk.roundtrip(&mut app);
    desk.roundtrip(&mut other);
    assert_eq!(desk.heard(), []);
    // The last one counts when it asks twice.
    app.call(two, "activate", vec![]);
    app.call(list, "commit", vec![]);
    app.call(list, "commit", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [asked(&[2, 3])]);
    assert_eq!(app.count(list, "done"), 1, "nothing has changed yet");

    // What Poise said that it cannot do, does nothing.
    let group = made(&app, list, "workspace_group")[1];
    app.call(two, "deactivate", vec![]);
    app.call(two, "assign", vec![A::O(group)]);
    app.call(two, "remove", vec![]);
    app.call(group, "create_workspace", vec![A::S("new")]);
    app.call(list, "commit", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), []);

    // One that is gone by then is not asked for.
    app.call(two, "activate", vec![]);
    desk.roundtrip(&mut app);
    show(&mut desk, &[shown(workspace(1, "1", 1))]);
    app.call(web, "activate", vec![]);
    app.call(list, "commit", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), []);
}

#[test]
fn a_screen_that_goes_takes_its_group_and_not_its_workspaces() {
    let mut desk = desk();
    let mut app = desk.app();
    let list = app.global("ext_workspace_manager_v1");
    desk.roundtrip(&mut app);
    let web = named(&app, list, "web");
    let groups = made(&app, list, "workspace_group");
    desk.screens(&[screen(1)]);
    desk.roundtrip(&mut app);
    assert_eq!(app.count(groups[1], "removed"), 1);
    assert_eq!(app.count(groups[1], "workspace_leave"), 1);
    assert_eq!(
        seen(&app, list)[2],
        format!("web state {HIDDEN} at [0] in None")
    );

    // It waits for its screen, and the host says so.
    let mut waits = workspace(2, "web", 2);
    waits.output = None;
    let [two, one, _] = usual();
    show(&mut desk, &[one, two, waits]);
    desk.roundtrip(&mut app);
    assert_eq!(app.count(web, "state"), 2, "the app knew it");

    desk.screens(&[screen(1), screen(5)]);
    let [two, one, _] = usual();
    show(&mut desk, &[one, two, shown(workspace(2, "web", 5))]);
    desk.roundtrip(&mut app);
    // The third group of this app.
    assert_eq!(
        seen(&app, list)[2],
        format!("web state {ACTIVE} at [0] in Some(2)")
    );
    assert_eq!(named(&app, list, "web"), web);
    app.call(groups[1], "destroy", vec![]);
    desk.roundtrip(&mut app);
}

#[test]
fn a_bar_that_learns_of_a_screen_late_hears_which_group_is_its() {
    let mut desk = desk();
    let (mut app, mut other) = (desk.app(), desk.app());
    let list = app.global("ext_workspace_manager_v1");
    let theirs = other.global("ext_workspace_manager_v1");
    desk.roundtrip(&mut app);
    desk.roundtrip(&mut other);
    let (name, version) = app.globals["wl_output"][1];
    let screen = app.bind("wl_output", name, version);
    desk.roundtrip(&mut app);
    desk.roundtrip(&mut other);
    let groups = made(&app, list, "workspace_group");
    assert_eq!(app.count(groups[0], "output_enter"), 0);
    assert_eq!(app.expect(groups[1], "output_enter").word(0), screen);
    assert_eq!(app.count(list, "done"), 2);
    assert_eq!(other.count(theirs, "done"), 1);
}

#[test]
fn a_bar_that_stops_hears_no_more() {
    let mut desk = desk();
    let mut app = desk.app();
    let list = app.global("ext_workspace_manager_v1");
    desk.roundtrip(&mut app);
    let two = named(&app, list, "2");
    app.call(list, "stop", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(app.count(list, "finished"), 1);
    app.call(two, "activate", vec![]);
    show(&mut desk, &[]);
    desk.roundtrip(&mut app);
    assert_eq!(app.count(two, "removed"), 0);
    app.call(two, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), []);
}

/// What it gave back is not made again.
#[test]
fn the_objects_go_in_any_order() {
    for order in orders() {
        let mut desk = desk();
        let mut app = desk.app();
        let list = app.global("ext_workspace_manager_v1");
        desk.roundtrip(&mut app);
        let one = named(&app, list, "1");
        let group = made(&app, list, "workspace_group")[0];
        for what in order {
            match what {
                0 => drop(app.call(one, "destroy", vec![])),
                1 => drop(app.call(group, "destroy", vec![])),
                _ => desk.screens(&[screen(2)]),
            }
            desk.roundtrip(&mut app);
            let mut now = usual();
            now[1].name += "!";
            show(&mut desk, &now);
            desk.roundtrip(&mut app);
            show(&mut desk, &usual());
            desk.roundtrip(&mut app);
        }
        assert_eq!(app.count(list, "workspace"), 3, "{order:?}");
        assert_eq!(app.count(list, "workspace_group"), 2, "{order:?}");
        desk.crash(app);
        show(&mut desk, &[]);
        let kept: String = desk.state().split_whitespace().collect();
        assert!(
            kept.contains("workspaces:Workspaces{all:[],bars:[],}"),
            "{order:?}"
        );
    }
}
