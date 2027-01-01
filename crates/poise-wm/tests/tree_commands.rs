//! Tier 1: every sway tree command on the pure window manager, with trees written as text.
//!
//! `H[a V[b c*]]` is a horizontal split of `a` and a vertical split of `b` and the focused `c`;
//! `T[..]` is tabbed, `S[..]` stacked, ` ~ x` floats, `x!` is fullscreen and `x$` sticky.
//! `poise-harness/tests/sway_parity.rs` checks the same commands against a real sway.

use poise_math::{Point, Rect};
use poise_wm::{
    ALL_LAYOUTS, ContainerChange, ContainerKind, LayoutMode, NodeId, WindowId, WmCommand, WmEvent,
    WmState, WorkspaceId, parse_sway_commands,
};
use proptest::prelude::*;

struct Desk {
    wm: WmState,
    windows: Vec<WindowId>,
}

impl Desk {
    /// Outputs of 1000x500, side by side.
    fn new(outputs: usize) -> Self {
        let mut wm = WmState::new();
        for i in 0..outputs {
            let rect = Rect::new(1000.0 * i as f32, 0.0, 1000.0, 500.0);
            wm.add_output(format!("O{i}"), rect, 1.0);
        }
        if let Some(first) = wm.find_output_by_name("O0") {
            wm.apply(WmCommand::FocusOutput(first));
        }
        Self {
            wm,
            windows: Vec::new(),
        }
    }

    /// `script` is commands separated by `;`, where `open <name>` opens a window.
    fn build(script: &str) -> Self {
        let mut desk = Self::new(2);
        desk.run(script);
        desk
    }

    fn open(&mut self, name: &str) -> WindowId {
        let (window, _) = self.wm.open_window(name, name);
        self.windows.push(window);
        window
    }

    fn run(&mut self, script: &str) {
        for command in script.split(';').map(str::trim).filter(|c| !c.is_empty()) {
            if let Some(name) = command.strip_prefix("open ") {
                self.open(name);
            } else {
                let (_, results) = self.wm.run_commands(command);
                assert!(results.iter().all(Result::is_ok), "{command}: {results:?}");
            }
            self.check(command);
        }
    }

    /// Run a command that must fail and change nothing.
    fn error(&mut self, command: &str) -> String {
        let before = self.all();
        let (_, results) = self.wm.run_commands(command);
        let error = results
            .into_iter()
            .find_map(Result::err)
            .unwrap_or_else(|| panic!("{command} should fail"));
        assert_eq!(self.all(), before, "{command} failed but changed the tree");
        self.check(command);
        error.to_string()
    }

    fn check(&self, after: &str) {
        if let Err(error) = self.wm.check_invariants() {
            panic!("after `{after}`: {error}\n{}", self.all());
        }
    }

    /// What a full layout from scratch would change: containers that an operation left where they
    /// were, and containers that no layout places at all. `None` when every rect is right.
    fn stale(&self) -> Option<String> {
        const UNPLACED: Rect = Rect::new(-9999.0, -9999.0, 1.0, 1.0);
        let mut fresh = self.wm.clone();
        // A root keeps its rect: floating containers are carried over from it.
        let roots: Vec<NodeId> = fresh.workspaces.values().map(|w| w.root).collect();
        for c in fresh.containers.values_mut() {
            if !roots.contains(&c.id) {
                c.rect = UNPLACED;
            }
        }
        fresh.set_gaps(fresh.inner_gap, fresh.outer_gap);
        self.wm
            .containers
            .values()
            .filter(|c| !self.wm.scratchpad.contains(&self.wm.toplevel(c.id)))
            .find_map(|c| {
                let right = fresh.containers[&c.id].rect;
                (right == UNPLACED || !c.rect.approx_eq(right, 0.5)).then(|| {
                    format!(
                        "{} is at {:?}, a full layout gives {right:?}\n{}",
                        self.describe(c.id),
                        c.rect,
                        self.all()
                    )
                })
            })
    }

    /// The same desk in a new process, whose outputs have other ids. Outputs not in `names` are
    /// gone.
    fn switched(&self, names: &[&str]) -> Self {
        let text = serde_json::to_string(&self.wm.session()).expect("session to JSON");
        let mut wm = WmState::new();
        for name in names.iter().rev() {
            let old = self.wm.outputs.values().find(|o| o.name == *name);
            let rect = old.map_or(Rect::new(0.0, 0.0, 800.0, 600.0), |o| o.rect);
            wm.add_output(*name, rect, 1.0);
        }
        (wm.inner_gap, wm.outer_gap) = (self.wm.inner_gap, self.wm.outer_gap);
        wm.restore_session(serde_json::from_str(&text).expect("session from JSON"))
            .expect("session fits");
        let desk = Self {
            wm,
            windows: self.windows.clone(),
        };
        desk.check("switch");
        desk
    }

    fn node(&self, name: &str) -> NodeId {
        self.wm
            .containers
            .values()
            .find(|c| c.as_leaf().is_some_and(|m| m.title == name))
            .map(|c| c.id)
            .unwrap_or_else(|| panic!("no window {name}"))
    }

    fn rect(&self, name: &str) -> Rect {
        self.wm.containers[&self.node(name)].rect
    }

    fn width(&self, name: &str) -> i32 {
        self.rect(name).w.round() as i32
    }

    fn describe(&self, id: NodeId) -> String {
        let c = &self.wm.containers[&id];
        let mut text = match &c.kind {
            ContainerKind::Leaf(meta) => meta.title.clone(),
            ContainerKind::Branch { layout, children } => {
                let letter = match layout {
                    LayoutMode::SplitH => 'H',
                    LayoutMode::SplitV => 'V',
                    LayoutMode::Tabbed => 'T',
                    LayoutMode::Stacked => 'S',
                };
                let inside: Vec<_> = children.iter().map(|n| self.describe(*n)).collect();
                format!("{letter}[{}]", inside.join(" "))
            }
        };
        if c.fullscreen.is_fullscreen() {
            text.push('!');
        }
        if c.sticky {
            text.push('$');
        }
        if self.wm.focused_node == Some(id) {
            text.push('*');
        }
        text
    }

    fn workspace(&self, id: WorkspaceId) -> String {
        let ws = &self.wm.workspaces[&id];
        let mut text = self.describe(ws.root);
        for id in &ws.floating {
            text += &format!(" ~ {}", self.describe(*id));
        }
        text
    }

    /// The focused workspace.
    fn tree(&self) -> String {
        self.workspace(self.wm.active_workspace_id().expect("workspace"))
    }

    fn named(&self, name: &str) -> String {
        self.workspace(self.wm.find_workspace_by_name(name).expect("workspace"))
    }

    fn all(&self) -> String {
        let mut text = String::new();
        for ws in self.wm.workspaces.values() {
            text += &format!("{}: {}\n", ws.name, self.workspace(ws.id));
        }
        for id in &self.wm.scratchpad {
            text += &format!("pad: {}\n", self.describe(*id));
        }
        text
    }
}

/// Run `script` and compare the focused workspace.
#[track_caller]
fn gives(script: &str, tree: &str) {
    assert_eq!(Desk::build(script).tree(), tree, "{script}");
}

const CROSS: &str = "open a; open b; splitv; open c"; // H[a V[b c*]]

#[test]
fn windows_open_next_to_the_focused_one() {
    gives("open a; open b; focus left; open c", "H[a c* b]");
    gives(CROSS, "H[a V[b c*]]");
    // Next to a floating window, a new one is tiled after the last tiled one.
    gives("open a; open b; floating enable; open c", "H[a c*] ~ b");
    // Inside a floating split, it joins that.
    gives("open a; floating enable; splitv; open b", "H[] ~ V[a b*]");
    gives("open a; open b; focus parent; open c", "H[a b c*]");
    // As in sway: also with the whole workspace focused, beside what had the focus last there.
    gives(
        "open a; open b; focus left; focus parent; open c",
        "H[a c* b]",
    );
    gives(
        "open a; layout splitv; focus parent; focus parent; move container to workspace 1; open b",
        "H[H[V[a] b*]]",
    );
}

#[test]
fn move_swaps_with_a_sibling_window() {
    gives("open a; open b; open c; move left", "H[a c* b]");
    gives("open a; open b; open c; move left; move right", "H[a b c*]");
}

#[test]
fn move_leaves_a_nested_split() {
    gives(&format!("{CROSS}; move left"), "H[a c* V[b]]");
    gives(&format!("{CROSS}; move up"), "H[a V[c* b]]");
    gives(&format!("{CROSS}; move up; move up"), "V[c* H[a V[b]]]");
    gives(&format!("{CROSS}; move down"), "V[H[a V[b]] c*]");
}

#[test]
fn move_enters_a_split() {
    gives(&format!("{CROSS}; focus left; move right"), "H[V[b a* c]]");
    gives(
        "open a; splitv; open b; focus right; focus parent; focus parent; splith; open c; \
         move left",
        "V[a b c*]",
    );
    gives(
        "open a; open b; layout tabbed; splitv; open c; move up",
        "H[T[a V[c* b]]]",
    );
}

#[test]
fn move_turns_the_workspace_when_no_split_runs_that_way() {
    gives("open a; open b; move up", "V[b* H[a]]");
    gives("open a; open b; move down", "V[H[a] b*]");
    gives("open a; open b; open c; move down; move left", "H[c* a b]");
}

#[test]
fn move_works_on_whole_containers() {
    gives(&format!("{CROSS}; focus parent; move left"), "H[V[b c]* a]");
    gives(
        &format!("{CROSS}; focus parent; move up"),
        "V[V[b c]* H[a]]",
    );
}

#[test]
fn move_goes_on_to_the_next_output() {
    let mut desk = Desk::build("open a; open b; move right");
    assert_eq!(desk.named("1"), "H[a]");
    assert_eq!(desk.named("2"), "H[b*]");
    desk.run("move left");
    assert_eq!(desk.tree(), "H[a b*]");
    // Nothing is left of the first output.
    desk.run("move left; move left");
    assert_eq!(desk.tree(), "H[b* a]");
    // An only child is at the edge of the workspace itself.
    gives("open a; splitv; move right", "H[a*]");
}

#[test]
fn move_of_floating_windows_is_in_pixels() {
    let mut desk = Desk::build("open a; open b; floating enable");
    let start = desk.rect("b");
    desk.run("move left; move down 30 px");
    let end = desk.rect("b");
    assert_eq!((end.x - start.x, end.y - start.y), (-10.0, 30.0));
}

#[test]
fn move_position_places_floating_windows() {
    let mut desk = Desk::build("open a; floating enable; resize set 200 px 100 px");
    let corner = |desk: &Desk| (desk.rect("a").x, desk.rect("a").y);
    desk.run("move position 20 30");
    assert_eq!(corner(&desk), (20.0, 30.0));
    desk.run("move position 10 ppt 10 ppt");
    assert_eq!(corner(&desk), (100.0, 50.0));
    desk.run("move position center");
    assert_eq!(corner(&desk), (400.0, 200.0));
    desk.run("move absolute position 1100 20");
    assert_eq!(corner(&desk), (1100.0, 20.0));
    assert_eq!(
        desk.named("2"),
        "H[] ~ a*",
        "its center is on the other output"
    );
    assert!(desk.error("move position pointer").contains("cursor"));
    desk.wm.pointer = Some(Point::new(5.0, 250.0));
    desk.run("move position pointer");
    assert_eq!(corner(&desk), (0.0, 200.0), "kept on the output");
    desk.run("floating disable");
    desk.error("move position 1 1");
}

#[test]
fn move_to_workspaces_and_back() {
    let mut desk = Desk::build(&format!("{CROSS}; move container to workspace 3"));
    assert_eq!(desk.tree(), "H[a V[b*]]");
    assert_eq!(desk.named("3"), "H[c]");
    desk.run("focus parent; move container to workspace number 3:name; workspace 3");
    assert_eq!(desk.tree(), "H[c V[b]*]");
    desk.run("[title=a] move window to workspace current");
    assert_eq!(desk.tree(), "H[c V[b a]*]");
    desk.run("workspace 4; workspace back_and_forth; move container to workspace back_and_forth");
    assert_eq!(desk.tree(), "H[c*]");
    // A split fills an empty workspace with its own children.
    assert_eq!(desk.named("4"), "V[b a]");
    // The whole workspace, when that is focused.
    desk.run("workspace 4; focus parent; move container to workspace 3; workspace 3");
    assert_eq!(desk.tree(), "H[c V[b a*]]");
}

#[test]
fn move_to_outputs_and_marks() {
    let mut desk = Desk::build("open a; mark here; open b; open c; move container to output right");
    assert_eq!(
        (desk.tree(), desk.named("2")),
        ("H[a b*]".into(), "H[c]".into())
    );
    desk.run("move container to output O1");
    assert_eq!(desk.named("2"), "H[c b]");
    desk.run("focus output right; move container to mark here");
    assert_eq!(desk.named("1"), "H[a b]");
    assert!(
        desk.error("move container to mark nowhere")
            .contains("nowhere")
    );
    assert!(
        desk.error("move container to output nowhere")
            .contains("nowhere")
    );
}

#[test]
fn windows_belong_to_an_output_also_while_hidden() {
    let mut desk = Desk::new(2);
    let output = |desk: &Desk, window| {
        let id = desk.wm.window_output(window).expect("an output");
        desk.wm.outputs[&id].name.clone()
    };
    let hidden = desk.open("hidden");
    desk.run("workspace 5");
    let parked = desk.open("parked");
    assert_eq!(output(&desk, hidden), "O0");
    // Workspace 5 goes away, and the focus is on the other output by then.
    desk.run("move scratchpad; focus output O1; focus output O0; workspace 1; focus output O1");
    assert_eq!(output(&desk, hidden), "O0");
    assert_eq!(output(&desk, parked), "O0");
    desk.run("scratchpad show");
    assert_eq!(output(&desk, parked), "O1");
    desk.run("move scratchpad; focus output O0");
    assert_eq!(output(&desk, parked), "O1");
    // Its output is unplugged.
    let o1 = desk.wm.find_output_by_name("O1").unwrap();
    desk.wm.remove_output(o1);
    assert_eq!(output(&desk, parked), "O0");
}

/// As in sway: `focus output` goes to what had the focus there, and switching to the workspace to
/// a window on it.
#[test]
fn focus_output_returns_to_a_whole_workspace() {
    let mut desk = Desk::build("open a; open b; focus parent; focus output right");
    desk.run("focus output left");
    assert_eq!(desk.tree(), "H[a b]*");
    desk.run("focus output left; focus output right");
    assert_eq!(desk.tree(), "H[a b]*");
    // What moves there goes beside everything, not beside the last window.
    desk.run("focus child; splitv; focus parent; focus parent; focus output right; open c");
    desk.run("move container to output left");
    assert_eq!(desk.named("1"), "H[a V[b] c]");
    desk.run("workspace 1");
    assert_eq!(desk.tree(), "H[a V[b] c*]");
}

/// Sway focuses the whole workspace then, and what is typed goes nowhere.
#[test]
fn focus_output_finds_the_window_that_stayed() {
    for there_and_back in [
        "move right; focus output left",
        "move container to output right; focus output right; focus output left",
    ] {
        let desk = Desk::build(&format!("open a; open b; {there_and_back}"));
        assert_eq!(desk.tree(), "H[a*]", "{there_and_back}");
    }
}

/// All of a workspace had the focus, and then it became empty: nothing is left of that.
#[test]
fn a_window_that_comes_to_an_emptied_workspace_is_what_focus_output_finds() {
    for leave in ["close", "[title=a] move container to workspace 5"] {
        let mut desk = Desk::build("open b; focus output right; open a; focus parent");
        desk.run("focus output left; mark b");
        if leave == "close" {
            let a = desk.windows[1];
            desk.wm.close_window(a);
        } else {
            desk.run(leave);
        }
        assert_eq!(desk.named("2"), "H[]", "{leave}");
        // It comes without the focus.
        desk.run("[con_mark=b] move container to workspace 2; focus output right");
        assert_eq!(desk.tree(), "H[b*]", "{leave}");
    }
}

/// Something with a window in it gets no focus of its own only because its neighbour left.
#[test]
fn the_focus_goes_to_the_window_that_stayed_and_not_to_its_split() {
    for leave in [
        "move container to output right",
        "move container to workspace 3",
        "move scratchpad",
        "move right; focus output left",
    ] {
        let mut desk = Desk::build("open a; move down; open b; move right");
        assert_eq!(desk.tree(), "H[V[a] b*]");
        desk.run(leave);
        assert_eq!(desk.tree(), "H[V[a*]]", "{leave}");
    }
}

#[test]
fn a_workspace_that_moves_focuses_its_last_window() {
    let mut desk = Desk::new(2);
    desk.run("open a; focus parent; move workspace to output right");
    assert_eq!(desk.tree(), "H[a*]");
    // Also when it is there already.
    desk.run("focus parent; move workspace to output O1");
    assert_eq!(desk.tree(), "H[a*]");
}

#[test]
fn focus_walks_the_tree() {
    let mut desk = Desk::build(CROSS);
    for (command, tree) in [
        ("focus up", "H[a V[b* c]]"),
        ("focus left", "H[a* V[b c]]"),
        // Back to the one in the split that had focus last.
        ("focus right", "H[a V[b* c]]"),
        ("focus parent", "H[a V[b c]*]"),
        ("focus parent", "H[a V[b c]]*"),
        ("focus child", "H[a V[b c]*]"),
        ("focus child", "H[a V[b* c]]"),
        ("focus next", "H[a V[b c*]]"),
        ("focus next", "H[a V[b* c]]"),
        ("focus prev", "H[a V[b c*]]"),
        ("focus parent; focus prev sibling", "H[a* V[b c]]"),
    ] {
        desk.run(command);
        assert_eq!(desk.tree(), tree, "{command}");
    }
}

#[test]
fn focus_wraps_as_configured() {
    use poise_wm::FocusWrapping;
    let mut desk = Desk::build("focus output right; open z; focus output left; open a; open b");
    let mut right_of_b = |wrapping| {
        desk.wm.focus_wrapping = wrapping;
        desk.run("[title=b] focus; focus right");
        let focused = desk.wm.focused_node.expect("focus");
        desk.describe(focused).replace('*', "")
    };
    assert_eq!(right_of_b(FocusWrapping::Yes), "z");
    assert_eq!(right_of_b(FocusWrapping::No), "z");
    assert_eq!(right_of_b(FocusWrapping::Force), "a");
    assert_eq!(right_of_b(FocusWrapping::Workspace), "a");
    let mut desk = Desk::new(1);
    desk.run("open a; open b; focus right");
    assert_eq!(desk.tree(), "H[a* b]");
    desk.wm.focus_wrapping = FocusWrapping::No;
    desk.run("focus left");
    assert_eq!(desk.tree(), "H[a* b]");
}

#[test]
fn a_window_that_opens_in_a_fullscreen_container_gets_the_focus() {
    let mut desk = Desk::build("open a; open b; fullscreen enable; splitv; open c");
    assert_eq!(desk.tree(), "H[a V[b c*]!]");
    desk.run("focus parent; fullscreen disable; focus left; fullscreen enable; open d");
    assert!(desk.tree().contains("a!*"), "{}", desk.tree());
}

#[test]
fn dialogs_of_a_fullscreen_window_show_above_it() {
    for mode in ["", " global"] {
        let mut desk = Desk::build(&format!("open a; open b; fullscreen enable{mode}"));
        let owner = desk.windows[1];
        let stranger = desk.open("stranger");
        let dialog = desk.open("dialog");
        let nested = desk.open("nested");
        assert_eq!(desk.wm.focused_window(), Some(owner));
        for (window, parent) in [(dialog, owner), (nested, dialog)] {
            desk.wm
                .apply_initial_placement(window, poise_wm::Placement::Floating, None);
            assert!(!desk.wm.is_window_visible(window));
            desk.wm.set_transient_for(window, Some(parent));
            assert!(desk.wm.is_window_visible(window));
            assert_eq!(desk.wm.focused_window(), Some(window));
        }
        // A loop of parents must not hang.
        desk.wm.set_transient_for(dialog, Some(nested));
        assert!(!desk.wm.is_window_visible(dialog));
        desk.wm.set_transient_for(dialog, Some(owner));
        desk.check("dialogs");
        assert!(!desk.wm.is_window_visible(stranger));
        desk.wm.close_window(nested);
        desk.wm.close_window(dialog);
        assert_eq!(desk.wm.focused_window(), Some(owner));
        desk.check("closed");
    }
}

#[test]
fn focus_changes_layers() {
    let mut desk = Desk::build("open a; open b; floating enable; focus mode_toggle");
    assert_eq!(desk.tree(), "H[a*] ~ b");
    desk.run("focus mode_toggle");
    assert_eq!(desk.tree(), "H[a] ~ b*");
    desk.run("focus tiling");
    assert_eq!(desk.tree(), "H[a*] ~ b");
    desk.run("focus floating");
    assert_eq!(desk.tree(), "H[a] ~ b*");
    desk.run("floating disable; focus left");
    assert!(desk.error("focus floating").contains("floating"));
}

#[test]
fn tabs_show_the_child_that_had_focus_last() {
    let desk = Desk::build(&format!("{CROSS}; layout tabbed; focus left; focus left"));
    assert_eq!(desk.tree(), "H[a* T[b c]]");
    let visible = |name: &str| {
        let i = ["a", "b", "c"]
            .iter()
            .position(|n| *n == name)
            .expect("window");
        desk.wm.is_window_visible(desk.windows[i])
    };
    assert_eq!(
        (visible("a"), visible("b"), visible("c")),
        (true, true, false)
    );
}

#[test]
fn split_wraps_one_container() {
    gives("open a; splitv", "V[a*]");
    gives("open a; open b; split v; split h", "H[a H[b*]]");
    gives("open a; open b; split toggle", "H[a V[b*]]");
    gives("open a; open b; splitt; splitt", "H[a H[b*]]");
    gives("open a; open b; splitv; split none", "H[a b*]");
    gives(
        &format!("{CROSS}; focus parent; split horizontal; open d"),
        "H[a H[V[b c] d*]]",
    );
    Desk::build(CROSS).error("split sideways");
}

#[test]
fn layout_changes_the_parent_split() {
    gives(&format!("{CROSS}; layout tabbed"), "H[a T[b c*]]");
    gives(&format!("{CROSS}; layout stacking"), "H[a S[b c*]]");
    gives(
        &format!("{CROSS}; layout tabbed; layout default"),
        "H[a V[b c*]]",
    );
    gives(&format!("{CROSS}; layout toggle split"), "H[a H[b c*]]");
    gives(
        &format!("{CROSS}; layout toggle tabbed splith"),
        "H[a T[b c*]]",
    );
    gives(
        &format!("{CROSS}; layout toggle splitv tabbed"),
        "H[a T[b c*]]",
    );
    gives(&format!("{CROSS}; layout toggle all"), "H[a S[b c*]]");
    gives(
        &format!("{CROSS}; focus parent; layout splitv"),
        "H[V[a V[b c]*]]",
    );
    let mut desk = Desk::build(CROSS);
    desk.error("layout");
    desk.error("layout bogus");
    desk.run("floating enable");
    assert!(desk.error("layout tabbed").contains("floating"));
}

#[test]
fn swap_exchanges_places_and_focus() {
    let mut desk = Desk::build(&format!("{CROSS}; [title=a] mark a"));
    desk.run("swap container with mark a");
    assert_eq!(desk.tree(), "H[c* V[b a]]");
    let id = desk.node("b").raw() + 100_000;
    desk.run(&format!("swap container with con_id {id}"));
    assert_eq!(desk.tree(), "H[b V[c* a]]");
    desk.run("focus parent");
    assert!(
        desk.error("swap container with mark a")
            .contains("ancestor")
    );
    desk.error("swap container with mark nowhere");
    desk.run("focus child; move container to workspace 3; [title=c] swap container with mark a");
    assert_eq!(
        (desk.tree(), desk.named("3")),
        ("H[b V[c*]]".into(), "H[a]".into())
    );
}

/// What comes out of the scratchpad gets the focus, and not the split that it comes into, where
/// what is typed goes nowhere.
#[test]
fn a_swap_with_a_hidden_window_focuses_what_came() {
    for swap in [
        "swap container with mark b",
        "[con_mark=b] swap container with mark a",
    ] {
        let mut desk =
            Desk::build("open a; mark a; layout toggle split; open b; mark b; move scratchpad");
        assert_eq!(desk.tree(), "H[V[a*]]");
        desk.run(swap);
        assert_eq!(desk.tree(), "H[V[b*]]", "{swap}");
    }
}

#[test]
fn resize_takes_from_the_neighbours_in_the_right_split() {
    let mut desk = Desk::build(CROSS);
    desk.run("resize grow width 100 px");
    assert_eq!(
        (desk.width("a"), desk.width("c")),
        (400, 600),
        "the split around c grows"
    );
    desk.run("resize shrink left 100 px");
    assert_eq!(desk.width("a"), 500);
    desk.run("resize grow up 50 px");
    assert_eq!(desk.rect("c").h.round(), 300.0);
    desk.run("resize grow width 10 ppt");
    assert_eq!(desk.width("a"), 400);
    desk.run("resize set width 25 ppt");
    assert_eq!(desk.width("c"), 250);
    desk.run("resize set 500 px 100 px");
    assert_eq!((desk.width("c"), desk.rect("c").h.round()), (500, 100.0));
    assert!(desk.error("resize grow right 10 px").contains("further"));
    desk.error("resize grow width 5000 px");
    desk.error("resize");
    desk.error("resize grow sideways 10");
    // Sizes survive a layout change and a new neighbour gets an average share.
    desk.run("focus left; resize set width 800 px; open d");
    assert_eq!(desk.width("d"), 333);
}

/// `resize set` is about the tile, not about the screen that its window covers meanwhile.
#[test]
fn resize_set_of_something_fullscreen_sets_its_tile() {
    for mode in ["fullscreen toggle", "fullscreen toggle global"] {
        let mut desk = Desk::build(&format!("open a; open b; {mode}"));
        desk.run(&format!("resize set width 30 ppt; {mode}"));
        assert_eq!((desk.width("a"), desk.width("b")), (700, 300), "{mode}");
        // Of the split around it, and of a window in that.
        for inside in ["", "focus child;"] {
            let mut desk = Desk::build(&format!("{CROSS}; focus parent; {mode}; {inside}"));
            desk.run("resize set width 30 ppt; [title=b] fullscreen disable; [title=a] focus");
            assert_eq!((desk.width("a"), desk.width("c")), (700, 300), "{mode}");
        }
        // Where the windows have an order of their own.
        let master = "poise_engine master-stack; open a; open b; focus left";
        let mut there = Desk::build(&format!("{master}; {mode}"));
        there.run(&format!("resize set width 30 ppt; {mode}"));
        let plain = Desk::build(&format!("{master}; resize set width 30 ppt"));
        assert_eq!(there.width("a"), plain.width("a"), "{mode}");
        assert_eq!(there.width("a"), 300, "{mode}");
    }
}

#[test]
fn resize_floating_containers() {
    let mut desk = Desk::build(&format!("{CROSS}; focus parent; floating enable"));
    desk.run("resize set 400 px 200 px; move position 0 0; resize grow right 50 px");
    let top = desk.wm.toplevel(desk.node("c"));
    assert_eq!(
        desk.wm.containers[&top].rect,
        Rect::new(0.0, 0.0, 450.0, 200.0)
    );
    assert_eq!(desk.width("b"), 450);
    desk.run("resize shrink width 50 px or 5 ppt");
    assert_eq!(desk.width("b"), 400);
}

#[test]
fn floating_takes_containers_out_of_the_tree() {
    gives("open a; open b; floating toggle", "H[a] ~ b*");
    gives(
        "open a; open b; floating toggle; floating toggle",
        "H[a b*]",
    );
    gives(
        &format!("{CROSS}; focus parent; floating enable"),
        "H[a] ~ V[b c]*",
    );
    // A command on a window in a floating split is about the split.
    gives(
        &format!("{CROSS}; focus parent; floating enable; focus child; floating disable"),
        "H[a V[b c*]]",
    );
    // The workspace itself.
    gives(
        &format!("{CROSS}; focus parent; focus parent; floating enable"),
        "H[] ~ H[a V[b c]]*",
    );
    let mut desk = Desk::build("open a; move scratchpad");
    desk.error("[title=a] floating toggle");
}

#[test]
fn moves_stay_inside_a_floating_split() {
    gives(
        &format!("{CROSS}; focus parent; floating enable; focus child; move up; move left"),
        "H[a] ~ V[c* b]",
    );
}

#[test]
fn sticky_containers_come_along() {
    let mut desk = Desk::build("open a; open b; floating enable; sticky enable; workspace 3");
    assert_eq!(desk.tree(), "H[]* ~ b$");
    desk.run("workspace 1; [title=b] sticky toggle; workspace 3");
    assert_eq!(desk.tree(), "H[]");
    desk.run("workspace 1; [title=b] sticky enable");
    assert!(
        desk.error("[title=b] move container to workspace 3")
            .contains("sticky")
    );
}

#[test]
fn fullscreen_works_on_any_container() {
    let mut desk = Desk::build(&format!("{CROSS}; focus parent; fullscreen; focus child"));
    assert_eq!(desk.tree(), "H[a V[b c*]!]");
    assert_eq!(desk.rect("b"), Rect::new(0.0, 0.0, 1000.0, 250.0));
    assert!(!desk.wm.is_window_visible(desk.windows[0]));
    desk.run("focus left");
    assert_eq!(
        desk.tree(),
        "H[a V[b c*]!]",
        "focus stays in what covers the screen"
    );
    // A second one ends the first.
    desk.run("fullscreen enable");
    assert_eq!(desk.tree(), "H[a V[b c!*]]");
    // Focusing what is covered ends it too.
    desk.run("[title=a] focus");
    assert_eq!(desk.tree(), "H[a* V[b c]]");
    desk.run("fullscreen toggle global");
    assert_eq!(desk.rect("a"), Rect::new(0.0, 0.0, 2000.0, 500.0));
    assert!(desk.error("workspace 3").contains("global"));
    desk.run("fullscreen disable; focus output right; open d; focus output left; fullscreen");
    // Windows that open behind it do not take the focus.
    desk.run("open e");
    assert_eq!(desk.tree(), "H[a!* e V[b c]]");
    // It moves by output.
    desk.run("move right");
    assert_eq!(desk.named("2"), "H[d a!*]");
}

/// As in sway: a window of a fullscreen container covers all outputs for a while, and then the
/// container covers its workspace again.
#[test]
fn a_container_stays_fullscreen_below_its_window_on_all_outputs() {
    let mut desk = Desk::build(&format!(
        "{CROSS}; focus parent; fullscreen; focus child; fullscreen toggle global"
    ));
    assert_eq!(desk.tree(), "H[a V[b c!*]!]");
    assert_eq!(desk.rect("c"), Rect::new(0.0, 0.0, 2000.0, 500.0));
    assert!(!desk.wm.is_window_visible(desk.windows[1]));
    desk.run("fullscreen toggle");
    assert_eq!(desk.tree(), "H[a V[b c*]!]");
    assert_eq!(desk.rect("c"), Rect::new(0.0, 250.0, 1000.0, 250.0));
    assert!(desk.wm.is_window_visible(desk.windows[1]));
    // Focusing what both cover ends both.
    desk.run("fullscreen toggle global; [title=a] focus");
    assert_eq!(desk.tree(), "H[a* V[b c]]");
    // One that is not around the window would hide it afterwards, so it ends.
    desk.run("fullscreen; [title=c] fullscreen toggle global; fullscreen toggle");
    assert_eq!(desk.tree(), "H[a V[b c*]]");
}

#[test]
fn fullscreen_works_on_everything_on_a_workspace() {
    let mut desk = Desk::build(&format!("{CROSS}; focus parent; focus parent"));
    assert_eq!(desk.tree(), "H[a V[b c]]*");
    let output = desk.wm.find_output_by_name("O0").expect("output");
    assert!(!desk.wm.is_output_covered(output));
    desk.run("fullscreen");
    assert_eq!(desk.tree(), "H[H[a V[b c]]!*]");
    assert!(desk.wm.is_output_covered(output));
    for window in desk.windows.clone() {
        assert!(desk.wm.is_window_visible(window));
    }
    // Once more ends it, and the workspace uses the same group the next time.
    desk.run("fullscreen");
    assert_eq!(desk.tree(), "H[H[a V[b c]]*]");
    assert!(!desk.wm.is_output_covered(output));
    desk.run("focus parent; fullscreen");
    assert_eq!(desk.tree(), "H[H[a V[b c]]!*]");

    // One window is its own group, and a tabbed workspace keeps its tabs.
    gives("open a; focus parent; fullscreen", "H[a!*]");
    gives(
        "open a; open b; focus parent; layout tabbed; fullscreen",
        "H[T[a b]!*]",
    );
    gives("open a; focus parent; fullscreen disable", "H[a]*");
    assert!(Desk::new(1).error("fullscreen").contains("empty"));
}

#[test]
fn commands_work_on_everything_on_a_workspace() {
    const ALL: &str = "open a; open b; focus parent";
    let mut desk = Desk::build(&format!("{ALL}; mark x"));
    assert_eq!(desk.tree(), "H[H[a b]*]");
    desk.run("focus child; [con_mark=x] fullscreen");
    assert_eq!(desk.wm.containers[&desk.node("a")].rect.h, 500.0);

    let mut desk = Desk::build(ALL);
    assert!(desk.error("move left").contains("output"));
    desk.run("move right");
    assert_eq!(desk.tree(), "H[H[a b]*]");
    assert!(desk.rect("a").x >= 1000.0);

    let mut desk = Desk::build(
        "focus output right; open c; mark x; focus output left; open a; open b; focus parent",
    );
    desk.run("swap container with mark x");
    assert_eq!(desk.tree(), "H[c*]");
    assert_eq!(desk.named("2"), "H[H[a b]]");
    desk.run("open d; mark y; focus parent");
    assert!(
        desk.error("swap container with mark y")
            .contains("ancestor")
    );

    gives(&format!("{ALL}; sticky enable"), "H[H[a b]$*]");
    for command in ["mark x", "sticky enable", "move right"] {
        assert!(Desk::new(2).error(command).contains("empty"), "{command}");
    }
}

#[test]
fn window_settings_work_on_whole_containers() {
    let mut desk = Desk::build(&format!("{CROSS}; blur enable; focus parent; blur toggle"));
    let blur = |desk: &Desk, name: &str| {
        desk.wm.containers[&desk.node(name)]
            .as_leaf()
            .and_then(|m| m.blur)
    };
    // The first window decides, so they do not flip apart.
    assert!(blur(&desk, "b").is_some());
    assert_eq!(blur(&desk, "b"), blur(&desk, "c"));
    assert_eq!(blur(&desk, "a"), None);
    desk.run("focus parent; blur disable");
    for name in ["a", "b", "c"] {
        assert_eq!(blur(&desk, name), Some(false));
    }
}

#[test]
fn layout_changes_a_floating_container() {
    gives(
        "open a; open b; splitv; open c; focus parent; floating enable; layout tabbed",
        "H[a] ~ T[b c]*",
    );
}

#[test]
fn scratchpad_cycles_and_keeps_whole_containers() {
    let mut desk =
        Desk::build("open a; open b; open c; move scratchpad; [title=b] move scratchpad");
    assert_eq!(desk.tree(), "H[a*]");
    for shown in ["c", "", "b", "", "c"] {
        desk.run("scratchpad show");
        let expected = if shown.is_empty() {
            "H[a*]".to_string()
        } else {
            format!("H[a] ~ {shown}*")
        };
        assert_eq!(desk.tree(), expected);
    }
    // On another workspace, it comes over.
    desk.run("focus output right; scratchpad show");
    assert_eq!(desk.named("2"), "H[] ~ c*");
    assert!(desk.rect("c").x >= 1000.0);
    // Tiled again, it is out of the scratchpad.
    desk.run("floating disable");
    assert_eq!(desk.wm.scratchpad.len(), 1);

    let mut desk = Desk::build(&format!("{CROSS}; focus parent; move scratchpad"));
    assert_eq!(desk.tree(), "H[a*]");
    desk.run("[title=b] scratchpad show");
    assert_eq!(desk.tree(), "H[a] ~ V[b c*]");
    let mut empty = Desk::build("open a");
    assert!(empty.error("scratchpad show").contains("empty"));
    assert!(empty.error("[title=a] scratchpad show").contains("empty"));
}

/// It follows a new size of the screen once: not again when it comes to another workspace.
#[test]
fn what_the_scratchpad_shows_follows_a_new_screen_size_once() {
    let mut desk = Desk::new(1);
    desk.run("open a; move scratchpad; scratchpad show; move position 650 300");
    let output = desk.wm.find_output_by_name("O0").unwrap();
    let old = desk.wm.outputs[&output].rect;
    let center = desk.rect("a").center();
    let new = Rect::new(0.0, 0.0, old.w * 2.0, old.h * 2.0);
    desk.wm.resize_output(output, new);
    let there = desk.rect("a");
    assert_eq!(there.center(), Point::new(center.x * 2.0, center.y * 2.0));
    desk.run("workspace 2; [title=a] scratchpad show");
    assert_eq!(desk.rect("a"), there);
}

#[test]
fn what_the_scratchpad_shows_comes_back_from_another_screen() {
    let mut desk = Desk::build("open a; move scratchpad; scratchpad show; move position 650 300");
    let here = desk.rect("a");
    desk.run("move container to workspace 2; focus output O0; [title=a] scratchpad show");
    assert_eq!(desk.rect("a"), here);
}

#[test]
fn marks_are_unique_and_toggle() {
    let mut desk = Desk::build("open a; mark x; mark --add y; open b");
    let marks = |desk: &Desk, name: &str| desk.wm.containers[&desk.node(name)].marks.clone();
    assert_eq!(marks(&desk, "a"), ["x", "y"]);
    desk.run("mark y");
    assert_eq!(
        (marks(&desk, "a"), marks(&desk, "b")),
        (vec!["x".into()], vec!["y".into()])
    );
    desk.run("mark --toggle y");
    assert!(marks(&desk, "b").is_empty());
    desk.run("mark --add --toggle z; mark z2; focus parent");
    assert_eq!(marks(&desk, "b"), ["z2"]);
}

#[test]
fn unmark_clears_one_mark_or_all() {
    let mut desk = Desk::build("open a; mark x; open b; mark y; mark --add z; unmark y");
    let count = |desk: &Desk| {
        desk.wm
            .containers
            .values()
            .map(|c| c.marks.len())
            .sum::<usize>()
    };
    assert_eq!(count(&desk), 2);
    desk.run("[title=b] unmark");
    assert_eq!(count(&desk), 1);
    desk.run("unmark");
    assert_eq!(count(&desk), 0);
}

#[test]
fn criteria_select_windows_and_containers() {
    let mut desk = Desk::build(&format!(
        "{CROSS}; focus parent; mark split; [title=a] focus"
    ));
    desk.run("[con_mark=split] move left");
    assert_eq!(desk.tree(), "H[V[b c] a*]");
    // Every match, and `,` goes on with the same ones.
    desk.run("[title=\"^[bc]$\"] mark --add m, floating enable, move position 0 0");
    assert!(desk.tree().contains("~"), "{}", desk.tree());
    assert!(
        desk.error("[title=nobody] kill")
            .contains("No matching node")
    );
    desk.error("[bogus=1] focus");
    desk.error("[title=\"(\"] focus");
    let id = desk.node("a").raw() + 100_000;
    desk.run(&format!("[con_id={id}] fullscreen"));
    assert!(desk.tree().contains("a!"), "{}", desk.tree());
}

#[test]
fn kill_asks_every_window_of_a_container_to_close() {
    let mut desk = Desk::build(&format!("{CROSS}; focus parent"));
    let (events, _) = desk.wm.run_commands("kill");
    let asked: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            WmEvent::WindowCloseRequested { window } => Some(*window),
            _ => None,
        })
        .collect();
    assert_eq!(asked, desk.windows[1..]);
}

#[test]
fn a_list_stops_at_an_invalid_command_only() {
    let mut desk = Desk::build("open a; open b");
    let (_, results) = desk
        .wm
        .run_commands("move container to mark none; focus left; nonsense; focus right");
    let ok: Vec<bool> = results.iter().map(Result::is_ok).collect();
    assert_eq!(ok, [false, true, false]);
    assert_eq!(desk.tree(), "H[a* b]");
}

#[test]
fn changes_are_announced() {
    let mut desk = Desk::build("open a; open b");
    let id = desk.node("b");
    for (command, change) in [
        ("move left", ContainerChange::Move),
        ("mark m", ContainerChange::Mark),
        ("fullscreen", ContainerChange::FullscreenMode),
        ("floating enable", ContainerChange::Floating),
        ("move scratchpad", ContainerChange::Move),
    ] {
        let (events, _) = desk.wm.run_commands(command);
        let expected = WmEvent::ContainerChanged { node: id, change };
        assert!(events.contains(&expected), "{command}: {events:?}");
    }
    let (events, _) = desk
        .wm
        .run_commands("[title=a] move container to workspace 3");
    assert!(
        events.iter().any(
            |e| matches!(e, WmEvent::WindowMoved { window, .. } if *window == desk.windows[0])
        )
    );
}

#[test]
fn the_configured_workspace_layout_goes_around_new_windows() {
    let mut desk = Desk::new(1);
    desk.wm.default_layout = LayoutMode::Tabbed;
    desk.run("open a; open b");
    assert_eq!(desk.tree(), "H[T[a b*]]");
}

#[test]
fn master_stack_keeps_one_flat_order() {
    let mut desk = Desk::build("open a; open b; open c");
    desk.run("poise_engine master-stack");
    desk.run("move up; move left");
    // The order is the layout's: the tree is as it was.
    assert_eq!(desk.tree(), "H[a b c*]");
    assert!(desk.rect("c").w > desk.rect("a").w);
    assert!(desk.rect("a").y < desk.rect("b").y);
    // Width moves the edge between master and stack; heights are the engine's.
    desk.run("resize grow width 10 px");
    desk.error("resize grow height 10 px");
}

/// Every rect of `names`, in that order.
fn rects_by_name(desk: &Desk, names: &[&str]) -> Vec<Rect> {
    names.iter().map(|n| desk.rect(n)).collect()
}

/// Trying an engine and going back must give the manual tree as it was, and leave the other
/// workspaces alone.
#[test]
fn an_engine_that_was_only_looked_at_leaves_the_manual_tree_as_it_was() {
    let names = ["a", "b", "c", "d", "e", "f"];
    let script = "workspace other; open x; open y; layout tabbed; workspace main; \
                  open a; open b; splitv; open c; open d; layout tabbed; \
                  open e; floating enable; open f; focus left; resize grow width 50 px";
    for engine in ["master-stack", "scrolling", "dwindle"] {
        let mut desk = Desk::build(script);
        let (before, rects) = (desk.all(), rects_by_name(&desk, &names));
        let other = rects_by_name(&desk, &["x", "y"]);
        desk.run(&format!("poise_engine {engine}"));
        assert_ne!(rects_by_name(&desk, &names), rects, "{engine} did nothing");
        assert_eq!(rects_by_name(&desk, &["x", "y"]), other, "{engine}");
        desk.run("workspace other; workspace main; poise_engine manual");
        assert_eq!(desk.all(), before, "{engine}");
        assert_eq!(rects_by_name(&desk, &names), rects, "{engine}");
        // Nor does a tree command change it meanwhile.
        desk.run(&format!("poise_engine {engine}"));
        let (_, results) = desk.wm.run_commands("layout stacking");
        assert!(results[0].is_err(), "{engine}");
        desk.run("poise_engine manual");
        assert_eq!(desk.all(), before, "{engine}");
    }
}

/// What a daily sway config binds, on a workspace with an engine: no window is lost, `check` holds
/// after every command, and the manual tree works again.
#[test]
fn daily_commands_on_an_engine_workspace_lose_no_window() {
    let daily = [
        "focus left",
        "focus right",
        "focus up",
        "focus down",
        "focus parent",
        "focus child",
        "move left",
        "move right",
        "move up",
        "move down",
        "layout toggle split",
        "layout tabbed",
        "resize grow width 10px",
        "resize shrink width 10px",
        "resize grow height 10px",
        "resize shrink height 10px",
        "fullscreen",
        "fullscreen",
        "floating toggle",
        "sticky toggle",
        "sticky toggle",
        "floating toggle",
        "move scratchpad",
        "scratchpad show",
        "scratchpad show",
        "move container to workspace number 2",
        "workspace number 2",
        "workspace number 1",
    ];
    for engine in ["master-stack", "scrolling", "dwindle"] {
        for start in 0..daily.len() {
            let mut desk = Desk::build(CROSS);
            desk.run(&format!("open d; layout tabbed; poise_engine {engine}"));
            for (step, command) in daily.iter().cycle().skip(start).take(60).enumerate() {
                // A command may be refused (no neighbour, nothing to resize), not break anything.
                desk.wm.run_commands(command);
                desk.check(&format!("{engine}: {command}"));
                if step == 20 {
                    desk.open("late");
                    desk.check(&format!("{engine}: open"));
                }
            }
            for ws in ["1", "2"] {
                desk.run(&format!("workspace number {ws}; poise_engine manual"));
            }
            let mut left: Vec<_> = desk
                .wm
                .containers
                .values()
                .filter_map(|c| c.as_leaf().map(|m| m.title.clone()))
                .collect();
            left.sort();
            assert_eq!(left, ["a", "b", "c", "d", "late"], "{engine} from {start}");
        }
    }
}

#[test]
fn undo_brings_the_tree_back() {
    let mut desk = Desk::build(CROSS);
    let before = desk.all();
    let commands = parse_sway_commands("focus parent; move left; floating enable; move scratchpad")
        .expect("commands");
    let preview = desk.wm.preview_commands(&commands);
    assert_eq!(desk.all(), before);
    assert!(preview.failures.is_empty(), "{:?}", preview.failures);
    desk.wm.apply_transaction("tree", commands);
    let after = desk.all();
    assert_ne!(after, before);
    desk.wm.undo().expect("undo");
    desk.check("undo");
    assert_eq!(desk.all(), before);
    desk.wm.redo().expect("redo");
    desk.check("redo");
    assert_eq!(desk.all(), after);
}

/// Everything a sequence can be made of. `%` is a window that may not exist.
const COMMANDS: &[&str] = &[
    "poise_window_zoom -20",
    "poise_window_zoom reset",
    "open",
    "open",
    "open",
    "open",
    "open",
    "close",
    "close",
    "splith",
    "splitv",
    "split toggle",
    "split none",
    "layout tabbed",
    "layout stacking",
    "layout splitv",
    "layout toggle all",
    "layout toggle split",
    "layout default",
    "focus left",
    "focus right",
    "focus up",
    "focus down",
    "focus parent",
    "focus parent",
    "focus child",
    "focus next",
    "focus prev sibling",
    "focus mode_toggle",
    "focus output right",
    "move left",
    "move right",
    "move up",
    "move down",
    "move left 50 px",
    "floating toggle",
    "sticky toggle",
    "fullscreen",
    "fullscreen",
    "fullscreen toggle global",
    "workspace 1",
    "workspace 3",
    "workspace back_and_forth",
    "move container to workspace 1",
    "move container to workspace 3",
    "move scratchpad",
    "scratchpad show",
    "scratchpad show",
    "mark m",
    "mark --add --toggle n",
    "unmark m",
    "move container to mark m",
    "swap container with mark m",
    "swap container with mark n",
    "move container to output right",
    "move workspace to output right",
    "move position center",
    "move absolute position 900 100",
    "resize grow width 10 ppt",
    "resize shrink up 40 px",
    "resize set 300 px 200 px",
    "[title=%] focus",
    "[title=%] move down",
    "[title=%] move scratchpad",
    "[title=%] floating toggle",
    "[title=%] fullscreen toggle",
    "[title=%] split toggle",
    "[title=%] move container to workspace 3",
    "[title=%] move container to workspace named",
    "[title=%] swap container with mark m",
    "[title=%] scratchpad show",
    "[tiling] focus next",
    "[floating] move scratchpad",
    "[con_mark=m] layout toggle all, move left, sticky toggle",
    "undo",
    "undo",
    "redo",
    "unplug",
    "plug",
    "engine",
    "engine",
    "engine",
    "poise_layout column_width cycle",
    "poise_layout scroll 300",
    "engine",
    "poise_layout toggle_split",
    "poise_layout swap_split",
    "poise_layout balance",
    "poise_layout preselect left",
    "drag",
    "drag end",
    "drag cancel",
];

/// Undo after an unplug does not bring the output back, and a switch to the next Poise agrees on
/// where everything is.
#[test]
fn a_switch_after_an_unplug_and_an_undo_keeps_the_tree() {
    let mut desk = Desk::new(2);
    for text in ["move workspace to output right", "splith"] {
        let commands = parse_sway_commands(text).expect("valid command");
        desk.wm.apply_transaction(text, commands);
    }
    desk.wm.undo().expect("undo");
    desk.open("w0");
    let o1 = desk.wm.find_output_by_name("O1").expect("O1");
    desk.wm.remove_output(o1);
    desk.wm.apply(WmCommand::FocusOutputName("O0".into()));
    desk.wm.undo().expect("undo");
    assert!(desk.wm.find_output_by_name("O1").is_none());
    assert_eq!(desk.switched(&["O0"]).all(), desk.all());
}

/// `PROPTEST_CASES` asks for a longer run.
fn cases() -> u32 {
    let wanted = std::env::var("PROPTEST_CASES").ok();
    wanted.and_then(|n| n.parse().ok()).unwrap_or(400)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases()))]

    /// No sequence of commands, undo steps and output changes breaks the tree, and a command
    /// that fails changes nothing.
    #[test]
    fn any_sequence_keeps_the_tree_sound(
        steps in prop::collection::vec((0..COMMANDS.len(), 0usize..8), 1..80)
    ) {
        replay(&steps)?;
    }
}

/// Run `steps`, pairs of an index into [`COMMANDS`] and a pick of a window, checking the tree
/// after each one.
fn replay(steps: &[(usize, usize)]) -> Result<(), TestCaseError> {
    let mut desk = Desk::new(2);
    let mut names = 0;
    let mut history = Vec::new();
    for &(step, pick) in steps {
        let command = COMMANDS[step].replace('%', &format!("^w{pick}$"));
        history.push(command.clone());
        match command.as_str() {
            "open" => {
                desk.open(&format!("w{names}"));
                names += 1;
            }
            "close" => {
                if !desk.windows.is_empty() {
                    let window = desk.windows.remove(pick % desk.windows.len());
                    desk.wm.close_window(window);
                }
            }
            "unplug" => {
                if let Some(o) = desk.wm.find_output_by_name("O1") {
                    desk.wm.remove_output(o);
                    // Its empty workspace waits for the next command, for a quick replug.
                    desk.wm.apply(WmCommand::FocusOutputName("O0".into()));
                }
            }
            "plug" => {
                if desk.wm.find_output_by_name("O1").is_none() {
                    desk.wm
                        .add_output("O1", Rect::new(1000.0, 0.0, 600.0, 900.0), 1.0);
                }
            }
            "drag" => {
                if let Some(window) = desk.wm.focused_window()
                    && let Some(at) = desk.wm.begin_floating_drag(window)
                {
                    let to = Rect::new(at.x + 150.0 * pick as f32, at.y + 20.0, at.w, at.h);
                    desk.wm.update_floating_drag(window, to);
                }
            }
            "drag cancel" => {
                if let Some(window) = desk.wm.focused_window() {
                    desk.wm.cancel_floating_drag(window);
                }
            }
            "drag end" => {
                if let Some(window) = desk.wm.focused_window() {
                    desk.wm.end_floating_drag(window);
                }
            }
            "engine" => {
                let kind = ALL_LAYOUTS[pick % ALL_LAYOUTS.len()];
                desk.wm.apply(WmCommand::SetWorkspaceEngine(kind));
            }
            "undo" => {
                let before = desk.all();
                if desk.wm.undo().is_some() {
                    prop_assert!(desk.wm.check_invariants().is_ok(), "{history:?}");
                    desk.wm.redo();
                    prop_assert_eq!(desk.all(), before, "redo after undo, {:?}", history);
                    desk.wm.undo();
                }
            }
            "redo" => {
                desk.wm.redo();
            }
            text => {
                let before = desk.all();
                let commands = parse_sway_commands(text).expect("valid command");
                let single = commands.len() == 1 && !text.starts_with('[');
                let outcome = desk.wm.apply_transaction(text, commands);
                if single && !outcome.failures.is_empty() {
                    prop_assert_eq!(desk.all(), before, "failed but changed: {:?}", history);
                }
            }
        }
        if let Err(error) = desk.wm.check_invariants() {
            prop_assert!(false, "{error}\nafter {history:?}\n{}", desk.all());
        }
        if let Some(stale) = desk.stale() {
            prop_assert!(false, "{stale}\nafter {history:?}");
        }
        let names: Vec<String> = desk.wm.outputs.values().map(|o| o.name.clone()).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        prop_assert_eq!(
            desk.switched(&names).all(),
            desk.all(),
            "after a switch, {:?}",
            history
        );
        let open = desk
            .windows
            .iter()
            .filter(|w| desk.wm.window_to_node.contains_key(w));
        prop_assert_eq!(
            open.count(),
            desk.windows.len(),
            "lost a window: {:?}",
            history
        );
    }
    Ok(())
}

/// A sequence proptest once failed on, by command text, each with its window pick.
fn replay_named(steps: &[(&str, usize)]) -> Result<(), TestCaseError> {
    let steps: Vec<_> = steps
        .iter()
        .map(|&(text, pick)| {
            let index = COMMANDS.iter().position(|c| *c == text);
            (index.unwrap_or_else(|| panic!("no command {text}")), pick)
        })
        .collect();
    replay(&steps)
}

#[test]
fn a_failed_move_after_a_replug_keeps_the_empty_workspace() {
    replay_named(&[
        ("open", 0),
        ("focus right", 0),
        ("open", 0),
        ("focus prev sibling", 0),
        ("focus up", 0),
        ("move workspace to output right", 0),
        ("splith", 0),
        ("move up", 0),
        ("splith", 0),
        ("workspace back_and_forth", 0),
        ("unplug", 0),
        ("workspace 1", 0),
        ("close", 7),
        ("plug", 0),
        ("move left", 0),
    ])
    .unwrap();
}

#[test]
fn a_swap_with_a_fullscreen_window_inside_leaves_one_on_the_workspace() {
    replay_named(&[
        ("open", 0),
        ("open", 0),
        ("focus parent", 0),
        ("mark --add --toggle n", 0),
        ("workspace 3", 0),
        ("open", 0),
        ("open", 0),
        ("open", 0),
        ("open", 0),
        ("fullscreen", 0),
        ("move container to workspace 1", 0),
        ("open", 0),
        ("open", 0),
        ("fullscreen", 0),
        ("swap container with mark n", 0),
    ])
    .unwrap();
}

#[test]
fn a_drag_that_ends_after_a_move_to_a_floating_window_changes_no_place() {
    replay_named(&[
        ("open", 0),
        ("floating toggle", 0),
        ("mark m", 0),
        ("open", 0),
        ("move container to mark m", 0),
        ("drag end", 0),
    ])
    .unwrap();
}

/// As in sway it floats too, and it keeps a place that can be seen.
#[test]
fn a_tile_moved_to_the_mark_of_a_floating_window_floats_where_it_was() {
    let mut desk = Desk::build("open a; floating enable; mark m; open b");
    let tile = desk.rect("b");
    desk.run("move container to mark m");
    assert_eq!(desk.tree(), "H[] ~ a ~ b*");
    assert_eq!(desk.rect("b"), tile.inset(24.0));

    // The same place as `floating enable` gives.
    let mut other = Desk::build("open a; floating enable; mark m; open b");
    other.run("floating enable");
    assert_eq!(desk.rect("b"), other.rect("b"));
}

#[test]
fn a_tile_moved_to_a_floating_window_on_another_output_is_seen_there() {
    let mut desk = Desk::build(
        "open a; floating enable; mark m; focus output O1; open b; move container to mark m",
    );
    assert_eq!(desk.named("1"), "H[] ~ a ~ b");
    let b = desk.rect("b");
    assert!(b.x >= 0.0 && b.right() <= 1000.0, "{b:?}");
    assert!(b.w > 100.0 && b.h > 100.0, "{b:?}");
    // A group too.
    desk.run("focus output O1; open c; splitv; open d; focus parent; move container to mark m");
    assert_eq!(desk.named("1"), "H[] ~ a ~ V[c d] ~ b");
    let c = desk.rect("c");
    assert!(c.x >= 0.0 && c.right() <= 1000.0 && c.w > 100.0, "{c:?}");
}

/// `H[a H[b c!]]` with the mark `g` on the inner split, on workspace 1.
const FULLSCREEN_INSIDE: &str = "open a; open b; splith; open c; focus parent; mark g; \
     focus child; fullscreen";

/// As in sway: the place of the one is fullscreen, so the other is that now, and not what is in it.
#[test]
fn a_swap_hands_fullscreen_to_the_whole_container() {
    let mut desk = Desk::build(&format!(
        "{FULLSCREEN_INSIDE}; workspace 3; open x; fullscreen"
    ));
    let (events, results) = desk.wm.run_commands("swap container with mark g");
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    desk.check("swap");
    assert_eq!(desk.tree(), "H[H[b c]!*]");
    assert_eq!(desk.named("1"), "H[a x]");
    assert_eq!(desk.stale(), None);
    // Everybody hears of it.
    for name in ["c", "x"] {
        let changed = WmEvent::ContainerChanged {
            node: desk.node(name),
            change: ContainerChange::FullscreenMode,
        };
        assert!(events.contains(&changed), "{name}: {events:?}");
    }
}

/// Fullscreen on all outputs goes along with the place too, and ends inside a container that
/// becomes fullscreen itself.
#[test]
fn a_swap_keeps_one_window_over_all_outputs() {
    let desk = Desk::build(
        "open a; mark a; workspace 3; open x; open y; fullscreen; [title=x] focus; \
         fullscreen toggle global; swap container with mark a",
    );
    let mode = |desk: &Desk, name: &str| desk.wm.containers[&desk.node(name)].fullscreen;
    assert_eq!(mode(&desk, "a"), poise_wm::FullscreenMode::Global);
    assert_eq!(mode(&desk, "x"), poise_wm::FullscreenMode::None);
    let desk = Desk::build(
        "open a; open b; splith; open c; focus parent; mark g; workspace 3; open x; \
         fullscreen; [title=c] fullscreen toggle global; [title=x] swap container with mark g",
    );
    assert_eq!(mode(&desk, "c"), poise_wm::FullscreenMode::None);
    assert_eq!(desk.named("3").replace('*', ""), "H[H[b c]!]");
}

#[test]
fn nothing_is_fullscreen_in_the_hidden_scratchpad() {
    for mode in ["", " toggle global"] {
        let mut desk = Desk::build(
            "open pad; mark pad; move scratchpad; open a; open b; splith; open c; focus parent; \
             mark g; focus child",
        );
        desk.run(&format!("fullscreen{mode}"));
        // `c` goes away inside its split, and the window from the scratchpad takes the place.
        desk.run("[con_mark=g] swap container with mark pad");
        assert_eq!(desk.tree().replace('*', ""), "H[a pad]", "{mode}");
        assert_eq!(desk.stale(), None);
    }
}

/// Every way to bring a container with a fullscreen window deep inside to a workspace that has
/// a fullscreen window leaves the one that came.
#[test]
fn what_arrives_fullscreen_ends_what_was_fullscreen() {
    let other = "focus output O1; open x; fullscreen; [con_mark=g] focus; focus parent";
    for (setup, command) in [
        ("", "move container to workspace 2"),
        ("", "move container to output O1"),
        ("", "[title=x] mark x; move container to mark x"),
        ("floating enable", "move container to workspace 2"),
    ] {
        // The split leaves while its window is fullscreen, so criteria name it.
        let mut desk = Desk::build(&format!(
            "open a; open b; splith; open c; focus parent; mark g; {setup}; {other}; \
             [title=c] fullscreen"
        ));
        for part in command.split("; ") {
            let part = match part.strip_prefix("[title=x]") {
                Some(_) => part.to_string(),
                None => format!("[con_mark=g] {part}"),
            };
            desk.run(&part);
        }
        let there = desk.named("2");
        assert_eq!(there.matches('!').count(), 1, "{command}: {there}");
        assert!(there.contains("c!"), "{command}: {there}");
        assert_eq!(desk.stale(), None, "{command}");
    }
}

/// A build before the rule was kept everywhere can hand over a tree that breaks it.
#[test]
fn a_switch_repairs_two_fullscreen_windows() {
    let mut desk = Desk::build("open pad; move scratchpad; open a; open b; [title=^a$] fullscreen");
    for name in ["b", "pad"] {
        let id = desk.node(name);
        let c = desk.wm.containers.get_mut(&id).expect("container");
        c.fullscreen = poise_wm::FullscreenMode::Workspace;
    }
    let after = desk.switched(&["O0", "O1"]).all();
    assert_eq!(after.matches('!').count(), 1, "{after}");
    assert!(after.contains("a!"), "{after}");
}

#[test]
fn a_workspace_keeps_the_focus_on_a_group() {
    let mut desk = Desk::build(
        "open a; open b; focus parent; fullscreen; workspace 9; workspace back_and_forth",
    );
    assert_eq!(desk.tree(), "H[H[a b]!*]");
    desk.run("fullscreen");
    assert_eq!(desk.tree(), "H[H[a b]*]");
}

/// 23 Dec, 16:08: two windows floated as one group, the other one closed, the scrolling engine
/// chosen while nothing tiled could show it, and the group tiled again. The strip gave its only
/// column half the output then; alone, it fills it. The group must be where its window is, not
/// where it floated.
#[test]
fn a_group_tiled_on_a_strip_is_where_its_window_is() {
    for engine in ["scrolling", "master-stack", "dwindle"] {
        let mut desk = Desk::build(
            "open chat; open term; focus parent; floating enable; move position 80 60; \
             [title=term] focus; move container to workspace 3; [title=chat] focus",
        );
        assert_eq!(desk.tree(), "H[] ~ H[chat*]");
        desk.run(&format!("poise_engine {engine}; floating toggle"));
        assert_eq!(desk.tree(), "H[H[chat*]]");
        let group = desk.wm.containers[&desk.node("chat")]
            .parent
            .expect("a group");
        assert_eq!(
            desk.wm.containers[&group].rect,
            desk.rect("chat"),
            "{engine}"
        );
        let full = Rect::new(0.0, 0.0, 1000.0, 500.0);
        assert_eq!(desk.rect("chat"), full, "{engine}");
        // Back on the manual tree, the only window has all of the workspace.
        desk.run("poise_engine manual");
        assert_eq!(desk.rect("chat"), full);
        assert_eq!(desk.stale(), None);
    }
}

#[test]
fn a_window_over_all_outputs_follows_every_change_of_them() {
    let mut desk = Desk::build("open a; fullscreen toggle global");
    let covers = |desk: &Desk, w: f32, after: &str| {
        assert_eq!(desk.rect("a"), Rect::new(0.0, 0.0, w, 500.0), "{after}");
        assert_eq!(desk.stale(), None, "{after}");
    };
    covers(&desk, 2000.0, "fullscreen");
    let o1 = desk.wm.find_output_by_name("O1").expect("O1");
    desk.wm
        .resize_output(o1, Rect::new(1000.0, 0.0, 600.0, 500.0));
    covers(&desk, 1600.0, "resize");
    desk.wm
        .configure_output(o1, Rect::new(1000.0, 0.0, 800.0, 500.0), 1.0, 60_000);
    covers(&desk, 1800.0, "configure");
    desk.wm.remove_output(o1);
    covers(&desk, 1000.0, "unplug");
    desk.wm
        .add_output("O1", Rect::new(1000.0, 0.0, 700.0, 500.0), 1.0);
    covers(&desk, 1700.0, "plug");
}

#[test]
fn a_fullscreen_group_is_not_dragged() {
    let mut desk = Desk::build("open a; floating enable; splith; focus parent; fullscreen");
    assert_eq!(desk.tree(), "H[] ~ H[a]!*");
    let a = desk.windows[0];
    let full = Rect::new(0.0, 0.0, 1000.0, 500.0);
    assert_eq!(desk.wm.begin_floating_drag(a), None);
    // Fullscreen that starts during a drag ends it for the layout.
    desk.run("fullscreen");
    let at = desk.wm.begin_floating_drag(a).expect("floats");
    desk.run("fullscreen");
    desk.wm.update_floating_drag(a, at);
    assert_eq!(desk.rect("a"), full);
    desk.wm.end_floating_drag(a);
    assert_eq!(desk.rect("a"), full);
    assert_eq!(desk.stale(), None);
}

#[test]
fn a_window_dragged_to_an_output_with_a_fullscreen_window_stays_in_reach() {
    replay_named(&[
        ("open", 0),
        ("[title=%] floating toggle", 0),
        ("open", 0),
        ("focus mode_toggle", 0),
        ("open", 0),
        ("splith", 0),
        ("fullscreen", 0),
        ("move container to output right", 0),
        ("drag", 4),
    ])
    .unwrap();
}

/// `a` floats on the first output and has the focus, `b` is fullscreen on the second.
fn beside_a_fullscreen_window() -> (Desk, WindowId, Rect) {
    let mut desk = Desk::build(
        "open a; floating enable; focus output O1; open b; fullscreen; [title=a] focus",
    );
    let a = desk.windows[0];
    let at = desk.wm.begin_floating_drag(a).expect("floats");
    (desk, a, at)
}

fn right_by(at: Rect, x: f32) -> Rect {
    Rect::new(at.x + x, at.y, at.w, at.h)
}

/// How the desktop shows `window`: whether it is not covered, and its place among the items.
fn shown(desk: &Desk, window: WindowId) -> (bool, usize) {
    let mut cache = poise_wm::desktop::DesktopCache::default();
    let desktop = cache.desktop(&desk.wm, &Default::default(), &Default::default());
    let find = |item: &poise_desktop::Item| match item {
        poise_desktop::Item::Window(p) if p.window == window => {
            Some(p.shown == poise_desktop::Shown::Normal)
        }
        _ => None,
    };
    let mut items = desktop.items.iter().enumerate();
    items
        .find_map(|(i, item)| Some((find(item)?, i)))
        .expect("placed")
}

#[test]
fn passing_over_a_fullscreen_window_changes_nothing_and_a_drop_there_ends_it() {
    let (mut desk, a, at) = beside_a_fullscreen_window();
    let before = desk.all();
    desk.wm.update_floating_drag(a, right_by(at, 1000.0));
    desk.check("over it");
    assert_eq!(desk.all(), before, "to pass over changes nothing");
    let (seen, z) = shown(&desk, a);
    assert!(seen && z > shown(&desk, desk.windows[1]).1, "above it");
    // A live switch now puts it where it was last in sight.
    let switched = desk.switched(&["O0", "O1"]);
    assert_eq!(switched.rect("a"), at);

    // Back again: nothing happened.
    desk.wm.update_floating_drag(a, right_by(at, 10.0));
    desk.wm.end_floating_drag(a);
    assert_eq!(desk.all(), before);

    desk.wm.begin_floating_drag(a).expect("floats");
    desk.wm.update_floating_drag(a, right_by(at, 1000.0));
    desk.wm.end_floating_drag(a);
    desk.check("dropped");
    assert_eq!(desk.tree(), "H[b] ~ a*", "in sight, with the focus");
    assert_eq!(desk.rect("a"), right_by(at, 1000.0));
    assert_eq!(desk.stale(), None);
}

#[test]
fn a_window_without_the_focus_gets_it_when_dropped_on_a_fullscreen_one() {
    let (mut desk, a, at) = beside_a_fullscreen_window();
    desk.run("[title=b] focus");
    desk.wm.update_floating_drag(a, right_by(at, 1000.0));
    desk.wm.end_floating_drag(a);
    desk.check("dropped");
    assert_eq!(desk.tree(), "H[b] ~ a*");
    assert_eq!(desk.stale(), None);
}

#[test]
fn a_dialog_is_dropped_on_its_own_fullscreen_window() {
    let (mut desk, a, at) = beside_a_fullscreen_window();
    let b = desk.windows[1];
    desk.wm.set_transient_for(a, Some(b));
    desk.wm.update_floating_drag(a, right_by(at, 1000.0));
    desk.wm.end_floating_drag(a);
    desk.check("dropped");
    assert_eq!(desk.tree(), "H[b!] ~ a*", "it shows above its window");
}

#[test]
fn a_drag_that_is_given_up_puts_everything_back() {
    for x in [200.0, 1000.0] {
        for fullscreen in [true, false] {
            let (mut desk, a, at) = beside_a_fullscreen_window();
            if !fullscreen {
                desk.run("[title=b] fullscreen disable; [title=a] focus");
            }
            let before = desk.all();
            desk.wm.update_floating_drag(a, right_by(at, x));
            desk.wm.cancel_floating_drag(a);
            desk.check("given up");
            assert_eq!((desk.all(), desk.rect("a")), (before, at));
            assert_eq!(desk.stale(), None);
        }
    }
    // A resize too.
    let (mut desk, a, at) = beside_a_fullscreen_window();
    desk.wm
        .update_floating_drag(a, Rect::new(at.x, at.y, at.w + 50.0, at.h + 50.0));
    desk.wm.cancel_floating_drag(a);
    assert_eq!(desk.rect("a"), at);
}

/// By command it is the same as by mouse: what has the focus is in sight.
#[test]
fn a_window_moved_over_a_fullscreen_one_by_position_is_in_sight() {
    let (mut desk, a, _) = beside_a_fullscreen_window();
    desk.wm.cancel_floating_drag(a);
    desk.run("move absolute position 1200 100");
    assert_eq!(desk.tree(), "H[b] ~ a*");
    assert_eq!(desk.stale(), None);
}

/// The floating window that went fullscreen during its drag is not put at its floating place.
#[test]
fn a_drag_that_ends_after_its_window_went_fullscreen_leaves_it_so() {
    let (mut desk, a, at) = beside_a_fullscreen_window();
    desk.wm.update_floating_drag(a, right_by(at, 100.0));
    desk.run("[title=a] fullscreen enable");
    desk.wm.end_floating_drag(a);
    desk.check("let go");
    assert_eq!(desk.rect("a"), Rect::new(0.0, 0.0, 1000.0, 500.0));
    assert_eq!(desk.stale(), None);
}
