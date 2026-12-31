//! With `poise_reduced_motion on` nothing moves by itself, whatever one does: a window, a workspace,
//! the overview, a picture in the row of windows and a pin are in their place in the frame after. The
//! hand still moves what it holds, and the row fades, for which nothing moves.

use poise_scene::BufferHandle;
use poise_types::OutputTransform;
use poise_types::WindowId;

use super::*;

impl Rig {
    /// A window with a picture, which opens in the next frame.
    fn arrive(&mut self) -> WindowId {
        let window = self.open();
        let picture = BufferHandle {
            id: window.raw(),
            width: 400,
            height: 300,
            opaque: true,
            generation: 1,
            turn: OutputTransform::Normal,
        };
        let surface = self.eng.surfaces[&window];
        (self.eng.scene.surfaces).commit_buffer(surface, Some(picture), vec![]);
        self.eng.settle(&mut self.shell, &mut Effects::new());
        window
    }

    /// `line`, as `swaymsg` sends it.
    fn say(&mut self, line: &str) {
        let (events, results) = self.shell.wm.run_commands(line);
        assert!(results.iter().all(Result::is_ok), "{line}: {results:?}");
        self.events(events);
    }

    fn events(&mut self, events: Vec<poise_wm::WmEvent>) {
        let mut fx = Effects::new();
        self.shell.handle_wm_events(&mut self.eng, events, &mut fx);
        self.eng.settle(&mut self.shell, &mut fx);
    }

    /// The row of windows is there, or gone: that it fades is no movement.
    fn end_fade(&mut self) {
        self.shell.window_row.end_fade(&mut self.eng.scene);
    }

    /// Whether something is on its way without a hand on it.
    fn glides(&self) -> bool {
        let look = self.shell.edge().expect("the edge look");
        self.eng.scene.has_active_animations() || look.has_running_effects()
    }

    /// Every way a movement begins, and whether one runs a frame after it.
    fn what_glides(&mut self) -> Vec<&'static str> {
        let mut found = Vec::new();
        let mut see = |rig: &mut Self, what, change: &dyn Fn(&mut Self)| {
            rig.rest();
            change(rig);
            rig.end_fade();
            rig.frame(0.008);
            if rig.glides() {
                found.push(what);
            }
        };
        see(self, "a window opens", &|r| _ = r.arrive());
        see(self, "a window moves", &|r| r.command("move left"));
        see(self, "the ring", &|r| r.command("focus right"));
        see(self, "a title bar goes", &|r| r.command("border toggle"));
        see(self, "fullscreen", &|r| r.command("fullscreen toggle"));
        see(self, "and back", &|r| r.command("fullscreen toggle"));
        see(self, "another workspace", &|r| r.command("workspace 2"));
        see(self, "a window there", &|r| _ = r.arrive());
        see(self, "the overview", &|r| r.command(TOGGLE));
        see(self, "it closes", &|r| r.command(TOGGLE));
        see(self, "the switcher", &|r| {
            r.hold_super(true);
            r.command(STEP);
        });
        see(self, "it goes there", &|r| r.hold_super(false));
        see(self, "a pin", &|r| r.command("poise_pin"));
        see(self, "one that shows", &|r| r.command("workspace 3"));
        see(self, "a pin goes", &|r| r.say("poise_pin off 1"));
        see(self, "a swipe lets go", &|r| {
            r.swipe_by(-200.0);
            r.lift_fingers(true);
        });
        see(self, "colours", &|r| {
            r.say("client.focused #00ff00 #00ff00 #000000; poise_style card 'fill #ff0000'");
        });
        see(self, "a window goes to its mark", &|r| {
            r.say("workspace 2; floating enable");
            r.rest();
            r.say(&r.marks());
            r.say("move scratchpad");
        });
        see(self, "it comes out", &|r| r.say("scratchpad show"));
        see(self, "a step in the row", &|r| {
            r.command(STAY);
            r.rest();
            r.command("poise_window_switcher prev");
        });
        see(self, "a window closes", &|r| {
            r.key(Modifiers::NONE, "escape");
            r.command("workspace 2");
            r.rest();
            r.command("kill");
        });
        found
    }

    /// What a panel says when it has a mark for the next window that is put away.
    fn marks(&self) -> String {
        let outputs = &self.shell.wm.outputs;
        let output = outputs.values().next().expect("an output");
        format!("poise_put_away_marks {} 40 1050 24 24", output.name)
    }

    fn swipe_by(&mut self, x: f32) {
        for step in [Step::Fingers(true), Step::Swipe(x, 0.0)] {
            self.step(&step);
        }
    }
}

fn two() -> Rig {
    let mut rig = Rig::new();
    rig.say("default_border pixel 3");
    rig.arrive();
    rig.arrive();
    rig.rest();
    rig
}

#[test]
fn nothing_glides_with_it_on_and_all_does_again_with_it_off() {
    let usual = two().what_glides();
    assert_eq!(usual.len(), 21, "the test sees too little: {usual:?}");

    let mut rig = two();
    rig.say("poise_reduced_motion on");
    assert_eq!(rig.what_glides(), [""; 0]);

    for back in ["poise_reduced_motion off", "poise_reduced_motion reset"] {
        let mut rig = two();
        rig.say("poise_reduced_motion on");
        rig.say(back);
        assert_eq!(rig.what_glides(), usual, "{back}");
    }
}

/// The settings of the user are not touched: they count again, also those that a command set
/// meanwhile.
#[test]
fn the_times_of_the_user_come_back() {
    let mut rig = two();
    rig.say("animation_duration_ms 700; poise_edge animation move 90");
    let look = |rig: &Rig| format!("{:?}", rig.shell.edge().expect("edge").config);
    let before = look(&rig);
    rig.say("poise_reduced_motion on");
    assert_ne!(look(&rig), before);
    rig.say("poise_edge animation close 50");
    assert!(!rig.shell.animates_layout(), "still on");
    rig.say("poise_edge animation close off; poise_reduced_motion reset");
    let after = look(&rig);
    rig.say("poise_reduced_motion on; poise_reduced_motion off");
    assert_eq!(look(&rig), after);
    let appearance = &rig.shell.config.appearance;
    assert_eq!(appearance.animation_duration_ms, 700.0);
    assert_eq!(appearance.motion().close_ms, 0.0);
}

/// What moves when it is turned on is in its place in the next frame.
#[test]
fn what_is_on_its_way_arrives() {
    for start in ["workspace 2", TOGGLE, "move left"] {
        let mut rig = two();
        rig.command(start);
        rig.frame(0.008);
        assert!(rig.glides(), "{start}");
        rig.say("poise_reduced_motion on");
        rig.frame(0.008);
        assert!(!rig.glides(), "{start}");
    }
}

/// Fingers that hold a workspace, and a pointer that holds a window, move it as ever.
#[test]
fn the_hand_still_moves_what_it_holds() {
    let mut rig = two();
    rig.command("workspace 2");
    rig.arrive();
    rig.say("poise_reduced_motion on");
    rig.rest();
    let at = |rig: &mut Rig| rig.seen_at("2");
    let from = at(&mut rig);
    rig.swipe_by(-100.0);
    let first = at(&mut rig);
    rig.step(&Step::Swipe(-100.0, 0.0));
    let second = at(&mut rig);
    assert!(from > first && first > second, "{from} {first} {second}");
    rig.lift_fingers(true);
    rig.frame(0.008);
    assert_eq!(at(&mut rig), from);

    let window = rig.arrive();
    rig.command("floating toggle");
    rig.rest();
    let drawn = |rig: &Rig| {
        let look = rig.shell.edge().expect("the edge look");
        let node = look.group_node_for_window(window).expect("drawn");
        rig.eng.scene.world_bounds(node).expect("a place")
    };
    let from = drawn(&rig);
    rig.point(from.center());
    rig.button(LEFT, true, SUPER);
    let to = from.translate(60.0, 40.0);
    rig.point(to.center());
    assert_eq!(drawn(&rig), to);
    rig.button(LEFT, false, SUPER);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Not one spring, on any input, with it on from the start. A `reload` is left out: it takes
    /// back what commands set.
    #[test]
    fn no_spring_runs_on_any_input(steps in steps()) {
        let mut rig = two();
        rig.say("poise_reduced_motion on");
        rig.rest();
        let reloads = |step: &Step| matches!(step, Step::Command(at) if COMMANDS[*at] == "reload");
        for step in steps.iter().filter(|step| !reloads(step)) {
            rig.step(step);
            rig.end_fade();
            rig.frame(0.008);
            prop_assert!(!rig.eng.scene.has_active_animations(), "after {step:?}");
        }
    }
}
