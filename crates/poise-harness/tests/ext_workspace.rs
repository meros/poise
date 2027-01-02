//! `ext_workspace_manager_v1`, as bars use it: what they see of the workspaces, and how they switch.

use poise_harness::common::{run, still_config};
use poise_harness::hosted::HostedDesk;
use poise_harness::raw_client::RawClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient};

/// A bar that has bound every screen.
struct Bar {
    app: RawClient,
    list: u32,
    screens: Vec<u32>,
}

impl Bar {
    fn new(socket: &std::path::Path) -> Self {
        let mut app = RawClient::connect(socket);
        let outputs = app.globals["wl_output"].clone();
        let screens = outputs
            .into_iter()
            .map(|(name, version)| app.bind("wl_output", name, version))
            .collect();
        let list = app.global("ext_workspace_manager_v1");
        app.expect(list, "done");
        Self { app, list, screens }
    }

    /// What is here now of the objects that came as `what`.
    fn here(app: &RawClient, list: u32, what: &str) -> Vec<u32> {
        let all = app.of(list, what).map(|e| e.word(0));
        all.filter(|o| app.count(*o, "removed") == 0).collect()
    }

    /// The name of the screen of a group.
    fn screen(app: &RawClient, group: u32) -> String {
        let on = app.of(group, "output_enter").last().map(|e| e.word(0));
        let name = on.and_then(|o| app.of(o, "name").last());
        name.map_or_else(|| "?".into(), |e| e.text(0))
    }

    /// "screen: name state" for each workspace, sorted.
    fn seen(app: &RawClient, list: u32) -> Vec<String> {
        let groups = Self::here(app, list, "workspace_group");
        let line = |handle: u32| {
            let is_in = |group: &&u32| {
                let times = |what| {
                    app.of(**group, what)
                        .filter(|e| e.word(0) == handle)
                        .count()
                };
                times("workspace_enter") > times("workspace_leave")
            };
            let screen = groups.iter().find(is_in);
            let screen = screen.map_or_else(|| "-".into(), |g| Self::screen(app, *g));
            let name = app.of(handle, "name").last().map(|e| e.text(0));
            let state = app.of(handle, "state").last().map_or(0, |e| e.word(0));
            let words = [(1, " active"), (2, " urgent"), (4, " hidden")];
            let words = words.iter().filter(|(bit, _)| state & bit != 0);
            let words: String = words.map(|(_, word)| *word).collect();
            format!("{screen}: {}{words}", name.unwrap_or_default())
        };
        let all = Self::here(app, list, "workspace");
        let mut all: Vec<_> = all.into_iter().map(line).collect();
        all.sort();
        all
    }

    #[track_caller]
    fn sees(&mut self, all: &[&str]) {
        let list = self.list;
        self.app.wait(|a| Self::seen(a, list) == all);
        assert_eq!(Self::seen(&self.app, list), all);
    }

    fn handle(&self, name: &str) -> u32 {
        let all = Self::here(&self.app, self.list, "workspace");
        let has = |h: &u32| (self.app.of(*h, "name").last()).is_some_and(|e| e.text(0) == name);
        all.into_iter().find(has).expect(name)
    }

    /// What a click on the button of a workspace does.
    fn click(&mut self, name: &str) {
        let handle = self.handle(name);
        self.app.call(handle, "activate", vec![]);
        self.app.call(self.list, "commit", vec![]);
    }
}

fn two_screens() -> HeadlessCompositor {
    HeadlessCompositor::start_with_two_outputs(640, 360, still_config())
}

fn window(comp: &HeadlessCompositor, name: &str) -> WaylandTestClient {
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel(name, name);
    app.wait_for_configure();
    app.commit_solid_shm_buffer(0xff20_4060);
    app
}

#[test]
fn a_bar_sees_the_workspaces_of_each_screen_as_they_change() {
    let comp = two_screens();
    run(&comp, "focus output HEADLESS-1");
    let mut bar = Bar::new(&comp.wayland_socket);
    assert_eq!(bar.screens.len(), 2);
    bar.sees(&["HEADLESS-1: 1 active", "HEADLESS-2: 2 active"]);

    let _one = window(&comp, "one");
    run(&comp, "workspace 7:mail");
    bar.sees(&[
        "HEADLESS-1: 1",
        "HEADLESS-1: 7:mail active",
        "HEADLESS-2: 2 active",
    ]);
    let one = bar.handle("1");

    // A window on one that is not shown asks for attention.
    run(&comp, "[app_id=\"^one$\"] urgent enable");
    bar.sees(&[
        "HEADLESS-1: 1 urgent",
        "HEADLESS-1: 7:mail active",
        "HEADLESS-2: 2 active",
    ]);
    run(&comp, "[app_id=\"^one$\"] urgent disable");
    run(&comp, "rename workspace 1 to code");
    bar.sees(&[
        "HEADLESS-1: 7:mail active",
        "HEADLESS-1: code",
        "HEADLESS-2: 2 active",
    ]);
    assert_eq!(bar.handle("code"), one, "it is the same one");

    // It goes to the other screen, and the empty one that is left is gone.
    run(&comp, "workspace code");
    bar.sees(&["HEADLESS-1: code active", "HEADLESS-2: 2 active"]);
    run(&comp, "workspace 7");
    run(&comp, "workspace code");
    run(&comp, "move workspace to output HEADLESS-2");
    bar.app
        .wait(|a| Bar::seen(a, bar.list).contains(&"HEADLESS-2: code active".to_owned()));
    let seen = Bar::seen(&bar.app, bar.list);
    assert!(
        seen.contains(&"HEADLESS-2: code active".to_owned()),
        "{seen:?}"
    );
    assert_eq!(bar.handle("code"), one);

    // A bar that comes now sees the same.
    let late = Bar::new(&comp.wayland_socket);
    assert_eq!(Bar::seen(&late.app, late.list), seen);
}

#[test]
fn a_bar_switches_to_a_workspace() {
    // To ask for the one that is shown is not "back" to the one before.
    let mut config = still_config();
    config.workspace_auto_back_and_forth = true;
    let comp = HeadlessCompositor::start_with_two_outputs(640, 360, config);
    run(&comp, "focus output HEADLESS-1");
    let _one = window(&comp, "one");
    run(&comp, "workspace 5");
    let _five = window(&comp, "five");
    let mut bar = Bar::new(&comp.wayland_socket);
    bar.sees(&[
        "HEADLESS-1: 1",
        "HEADLESS-1: 5 active",
        "HEADLESS-2: 2 active",
    ]);
    let focused = || {
        let all = comp.get_workspaces();
        all.into_iter().find(|w| w.focused).map(|w| w.name)
    };
    bar.click("1");
    bar.sees(&[
        "HEADLESS-1: 1 active",
        "HEADLESS-1: 5",
        "HEADLESS-2: 2 active",
    ]);
    assert_eq!(focused().as_deref(), Some("1"));
    bar.click("1");
    bar.app.roundtrip();
    assert_eq!(focused().as_deref(), Some("1"));
    // It is shown already, and gets the focus.
    bar.click("2");
    bar.app.roundtrip();
    assert_eq!(focused().as_deref(), Some("2"));
}

#[test]
fn a_screen_that_goes_and_comes_back_has_its_group() {
    let comp = two_screens();
    run(&comp, "focus output HEADLESS-2");
    let _app = window(&comp, "app");
    let mut bar = Bar::new(&comp.wayland_socket);
    let groups = |bar: &Bar| Bar::here(&bar.app, bar.list, "workspace_group").len();
    assert_eq!(groups(&bar), 2);
    run(&comp, "output HEADLESS-2 disable");
    bar.sees(&["HEADLESS-1: 1 active", "HEADLESS-1: 2"]);
    assert_eq!(groups(&bar), 1);
    run(&comp, "output HEADLESS-2 enable");
    assert!(bar.app.wait(|a| a.globals["wl_output"].len() == 2));
    let (name, version) = *bar.app.globals["wl_output"].last().expect("a screen");
    bar.app.bind("wl_output", name, version);
    bar.sees(&["HEADLESS-1: 1 active", "HEADLESS-2: 2 active"]);
}

/// Run a command that must succeed.
#[track_caller]
fn tell(desk: &HostedDesk, command: &str) {
    let reply = desk.command(command);
    assert!(!reply.contains("\"success\": false"), "{command}: {reply}");
}

/// The same manager goes on, as the bar knows it. The lists are made again.
#[test]
fn it_goes_on_over_a_live_switch() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--second-output"]);
    tell(&desk, "focus output HEADLESS-1");
    let mut bar = Bar::new(&desk.wayland_socket);
    bar.sees(&["HEADLESS-1: 1 active", "HEADLESS-2: 2 active"]);
    tell(&desk, "focus output HEADLESS-2; workspace 2");
    bar.click("1");
    desk.wait_until_saved();
    for _ in 0..2 {
        tell(&desk, "focus output HEADLESS-2");
        desk.wait_until_saved();
        desk.kill_and_wait();
        bar.app.roundtrip();
        bar.sees(&["HEADLESS-1: 1 active", "HEADLESS-2: 2 active"]);
        // What it once clicked is not clicked again.
        let focused = desk.workspaces().into_iter().find(|w| w.focused);
        assert_eq!(focused.map(|w| w.name).as_deref(), Some("2"));
    }
    tell(&desk, "rename workspace 2 to web");
    bar.sees(&["HEADLESS-1: 1 active", "HEADLESS-2: web active"]);
    bar.click("1");
    let on_one = || desk.workspaces().iter().any(|w| w.focused && w.name == "1");
    assert!(bar.app.wait(|_| on_one()));
}
