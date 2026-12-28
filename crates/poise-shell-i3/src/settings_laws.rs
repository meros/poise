//! The laws of settings: those that count follow from the config and from what commands set, by
//! whatever way they came. On random commands.

use std::path::PathBuf;

use poise_config::{LookKind, PoiseConfig};
use poise_shell::{Effect, Effects};
use poise_types::Setting;
use poise_wm::{OwnGaps, WmEvent, WmState};
use proptest::prelude::*;
use proptest::sample::subsequence;

use crate::ShellI3;
use crate::config::give_wm;
use crate::laws::Fake;
use crate::runtime_settings::RuntimeSettings;

const FILE: &str = "gaps inner 6\ngaps top 3\nworkspace 2 gaps inner 1\ncorner_radius 12\n\
                    client.focused #ff0000 #ff0000 #ffffff\nlayer_effects bar blur enable\n\
                    for_window [app_id=\"old\"] floating enable\noutput * bg #101010 solid_color\n\
                    input type:keyboard xkb_layout se\nbindsym x nop\nmode m {\nbindsym x nop\n}\n";

/// Commands that set something until a reload; those of one group are about the same thing. After
/// `=`: the line of a config that says the same.
const COMMANDS: &[&[&str]] = &[
    &["default_border pixel 7", "default_border none"],
    &["default_floating_border pixel 0"],
    &["floating_snap off", "floating_snap toggle"],
    &["hide_lone_tab on", "hide_lone_tab toggle"],
    &["corner_radius 3", "corner_radius 30"],
    &["smart_corner_radius on"],
    &["blur_xray on"],
    &["blur_passes 1"],
    &["blur_radius 1"],
    &["blur_noise 1"],
    &["blur_brightness 2"],
    &["blur_contrast 2"],
    &["blur_saturation 2"],
    &["shadow_blur_radius 9"],
    &["shadow_offset 1 2"],
    &["shadow_color #ff0000"],
    &["shadow_inactive_color #ff0000"],
    &["default_dim_inactive 0.5"],
    &["dim_inactive_colors.unfocused #0000ff"],
    &["dim_inactive_colors.urgent #0000ff"],
    &["font pango:Sans Medium 14"],
    &["title_align right"],
    &["titlebar_padding 9 9"],
    &["animation_duration_ms 0"],
    &[
        "poise_reduced_motion on",
        "poise_reduced_motion on; poise_reduced_motion reset",
    ],
    &["poise_pin_size large"],
    &["poise_pin_corner top_left"],
    &["poise_edge lone_ring on"],
    &["poise_edge next_window always"],
    &["poise_edge lines off"],
    &["poise_edge tone light"],
    &["poise_edge corner_shape 5"],
    &["poise_edge shadows_under all"],
    &["poise_edge tabs solid"],
    &["poise_edge open_scale 0.5"],
    &["poise_edge animation open off"],
    &["poise_edge animation close 90"],
    &["poise_edge animation move 90"],
    &["poise_edge animation ring off"],
    &[
        "gaps inner all set 9 = gaps inner 9",
        "gaps inner all plus 5; gaps inner all plus 5",
    ],
    &[
        "gaps left all set 30 = gaps left 30",
        "gaps outer all set 5 = gaps outer 5",
        "gaps top all toggle 8",
    ],
    &["workspace 2 gaps outer -4 = workspace 2 gaps outer -4"],
    &["client.focused #00ff00 #00ff00 #000000"],
    &["client.unfocused #00ff00 #00ff00 #000000 = client.unfocused #00ff00 #00ff00 #000000"],
    &[
        "poise_style card 'radius 3; fill #ff0000' = poise_style card 'radius 3; fill #ff0000'",
        "poise_style card.pin 'padding 4'; poise_style card.pin 'material dock'",
        "poise_style reset",
    ],
    &["seat * hide_cursor 500 = seat * hide_cursor 500"],
    &["seat * hide_cursor when-typing enable"],
    &["input type:touchpad tap enabled"],
    &["input * xkb_layout de"],
    &[
        "for_window [app_id=\"x\"] opacity 0.5 = for_window [app_id=\"x\"] opacity 0.5",
        "for_window [app_id=\"old\"] floating enable",
    ],
    &[
        "layer_effects bar liquid_glass enable = layer_effects bar liquid_glass enable",
        "layer_effects dock blur enable",
    ],
    &["output * bg #ff0000 solid_color = output * bg #ff0000 solid_color"],
    &["poise_look retro"],
    &["poise_private_layer bar on"],
];

/// Not settings, but a reload takes them back too.
const STATE: &[&str] = &["gaps inner current set 40", "mode m"];

struct Desk {
    shell: ShellI3,
    eng: Fake,
    fx: Effects,
}

impl Desk {
    fn new(config: PoiseConfig, path: Option<PathBuf>) -> Self {
        let animate = config.appearance.animates();
        let mut shell = ShellI3::new(config, path, animate);
        let screen = poise_math::Rect::new(0.0, 0.0, 1000.0, 600.0);
        shell.wm.add_output("A", screen, 1.0);
        // A lone tab, for its bar, and a window that floats, for its border.
        shell.wm.open_window("one", "app");
        shell.wm.run_commands("layout tabbed");
        shell.wm.open_window("two", "app");
        shell.wm.run_commands("floating enable");
        let _ = shell.wm.relayout_all();
        Self {
            shell,
            eng: Fake::new(),
            fx: Effects::new(),
        }
    }

    fn of(text: &str) -> Self {
        let config = PoiseConfig::from_sway_config(text);
        assert!(config.parse_warnings.is_empty(), "{config:?}");
        Self::new(config, None)
    }

    /// Run `line` as `swaymsg` does. What it answers.
    fn run(&mut self, line: &str) -> Result<(), String> {
        let line = line.split(" = ").next().unwrap_or(line);
        let (events, results) = self.shell.wm.run_commands(line);
        self.shell
            .handle_wm_events(&mut self.eng, events, &mut self.fx);
        let failed = results.into_iter().find_map(Result::err);
        failed.map_or(Ok(()), |err| Err(err.to_string()))
    }

    fn reload(&mut self) {
        self.shell.reload(&mut self.eng, &mut self.fx);
    }

    /// The next Poise, with `text` as its config, goes on with the session of this one.
    fn next(&self, text: &str) -> Self {
        let mut next = Self::of(text);
        next.shell.wm = {
            let mut wm = WmState::new();
            give_wm(&mut wm, &next.shell.config, &next.shell.keymap);
            wm
        };
        let bytes = self.shell.session_snapshot();
        next.shell
            .restore_session(&mut next.eng, &bytes, &mut next.fx);
        next
    }

    /// All that the settings are and give, for a comparison.
    fn facts(&self) -> String {
        let shell = &self.shell;
        let edge = shell.edge().map(|edge| {
            let mut config = edge.config.clone();
            config.animate_layout |= shell.animate_after_restore == Some(true);
            config
        });
        let mode = &shell.wm.active_binding_mode;
        let mut config = shell.config.clone();
        // A pattern is compiled when it is used first.
        config.window_rules.iter_mut().for_each(|r| r.precompile());
        format!("{config:#?}\n{:#?}\n{edge:#?}\n{mode}", shell.engine)
    }

    /// Every window is where these settings put it.
    fn laid_out(&self, after: &str) {
        let mut again = self.shell.wm.clone();
        let _ = again.relayout_all();
        let places = |wm: &WmState| {
            let places = wm.containers.values().map(|c| c.rect);
            places.collect::<Vec<_>>()
        };
        assert_eq!(places(&self.shell.wm), places(&again), "after {after}");
    }

    /// The WM has what the settings that count give, and nothing else in any of its fields.
    fn wm_agrees(&self) {
        let shell = &self.shell;
        let mut again = shell.wm.clone();
        give_wm(&mut again, &shell.config, &shell.keymap);
        let [is, wanted] = [&shell.wm, &again].map(|wm| format!("{wm:#?}"));
        assert_same(&is, &wanted, "the WM's fields");
    }
}

/// Both are long: show the lines that differ.
#[track_caller]
fn assert_same(is: &str, wanted: &str, what: &str) {
    let differ = is.lines().zip(wanted.lines()).filter(|(a, b)| a != b);
    let differ: Vec<_> = differ.take(6).collect();
    assert!(is == wanted, "{what}: {differ:#?}");
}

/// Some of the groups, a command of each, in any order.
fn independent() -> impl Strategy<Value = Vec<&'static str>> {
    subsequence(COMMANDS, 0..COMMANDS.len())
        .prop_flat_map(|groups| {
            let one = groups.into_iter().map(proptest::sample::select);
            one.collect::<Vec<_>>()
        })
        .prop_shuffle()
}

/// Any commands, also several about the same thing.
fn any_commands() -> impl Strategy<Value = Vec<&'static str>> {
    let all: Vec<&str> = COMMANDS
        .concat()
        .into_iter()
        .chain(STATE.to_vec())
        .collect();
    prop::collection::vec(proptest::sample::select(all), 0..12)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    /// The WM computes with some settings at once, and the shell gives it all of them: the same.
    #[test]
    fn after_each_command_everything_has_the_settings_that_count(commands in any_commands()) {
        let mut desk = Desk::of(FILE);
        desk.wm_agrees();
        for command in commands {
            desk.run(command).map_err(TestCaseError::fail)?;
            desk.wm_agrees();
            desk.laid_out(command);
            let fresh = Desk::new(desk.shell.config.clone(), None);
            let look = |desk: &Desk| format!("{:#?}", desk.shell.edge().map(|e| &e.config));
            assert_same(&look(&desk), &look(&fresh), command);
        }
    }

    /// But for the look and the private layers, which docs/SETTINGS.md names. Wherever it is in a
    /// line, and with commands of their own before it.
    #[test]
    fn a_reload_is_a_fresh_start(
        commands in any_commands(),
        line in any_commands(),
        at in any::<prop::sample::Index>(),
        change in any::<bool>(),
    ) {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), FILE).unwrap();
        let load = || PoiseConfig::load_file(file.path()).unwrap();
        let mut desk = Desk::new(load(), Some(file.path().to_owned()));
        for command in commands.iter().filter(|c| !c.starts_with("poise_look")) {
            desk.run(command).map_err(TestCaseError::fail)?;
        }
        if change {
            std::fs::write(file.path(), "gaps inner 1\nfloating_snap off\nbindsym y nop\n").unwrap();
        }
        let command = |c: &&str| c.split(" = ").next().unwrap_or(c).to_owned();
        let line = line.iter().filter(|c| !c.starts_with("poise_look"));
        let mut line: Vec<String> = line.map(command).collect();
        line.insert(at.index(line.len() + 1), "reload".into());
        let line = line.join("; ");
        desk.shell.ipc.events.clear();
        desk.run(&line).map_err(TestCaseError::fail)?;
        desk.laid_out(&line);
        let told = desk.shell.ipc.events.iter().rev().find_map(|e| match e {
            WmEvent::BindingModeChanged { mode } => Some(mode.as_str()),
            _ => None,
        });
        prop_assert!(told.is_none_or(|mode| mode == "default"), "{told:?} after {line}");
        let mut fresh = Desk::new(load(), Some(file.path().to_owned()));
        assert_same(&desk.facts(), &fresh.facts(), "the settings");
        desk.wm_agrees();
        prop_assert!(desk.shell.wm.workspaces.values().all(|w| w.gaps == OwnGaps::default()));
        fresh.shell.wm.overrides.private_layers = desk.shell.wm.overrides.private_layers.clone();
        prop_assert_eq!(desk.shell.runtime_settings(), fresh.shell.runtime_settings());
    }

    #[test]
    fn the_order_of_independent_commands_does_not_count(
        (commands, other) in independent().prop_flat_map(|c| (Just(c.clone()), Just(c).prop_shuffle()))
    ) {
        let after = |commands: &[&str]| {
            let mut desk = Desk::of(FILE);
            for command in commands {
                desk.run(command).expect(command);
            }
            // `input` lines are one list, in which the later one wins.
            desk.shell.config.input.commands.sort_by_key(|(selector, _)| selector.clone());
            desk.shell.refresh_engine_config();
            desk.facts()
        };
        assert_same(&after(&commands), &after(&other), "the settings");
    }

    /// A live switch changes nothing, however often.
    #[test]
    fn a_session_goes_on_with_the_same_settings(commands in any_commands()) {
        let mut desk = Desk::of(FILE);
        for command in commands {
            desk.run(command).map_err(TestCaseError::fail)?;
        }
        let next = desk.next(FILE);
        assert_same(&next.facts(), &desk.facts(), "after a switch");
        next.wm_agrees();
        let third = next.next(FILE);
        assert_same(&third.facts(), &desk.facts(), "after two");
        prop_assert_eq!(third.shell.runtime_settings(), desk.shell.runtime_settings());
        prop_assert_eq!(&third.shell.wm.overrides, &desk.shell.wm.overrides);
    }
}

/// A command sets what the same line at the end of the config sets.
#[test]
fn a_command_is_the_line_in_the_config() {
    let mut compared = 0;
    for command in COMMANDS.concat() {
        let (run, line) = match command.split_once(" = ") {
            Some((run, line)) => (run, line),
            None => {
                let words: Vec<&str> = command.split(' ').collect();
                match Setting::parse(words[0], &words[1..]) {
                    Some(Ok(_)) => (command, command),
                    _ => continue,
                }
            }
        };
        let mut desk = Desk::of(FILE);
        let before = desk.shell.config.clone();
        desk.run(run).expect(run);
        assert_ne!(desk.shell.config, before, "{run} did nothing");
        let said = Desk::of(&format!("{FILE}{line}\n"));
        assert_same(&desk.facts(), &said.facts(), run);
        compared += 1;
    }
    assert!(compared > 40, "{compared}");
}

/// The next build reads its own config: what no command set follows it.
#[test]
fn an_edited_config_counts_after_a_switch() {
    let mut desk = Desk::of(FILE);
    desk.run("gaps outer all set 10; corner_radius 5").unwrap();
    let edited = "gaps inner 20\ngaps outer 1\ncorner_radius 40\nfloating_snap off\n";
    let next = desk.next(edited).shell.config;
    let layout = &next.layout;
    assert_eq!((layout.inner_gap, layout.outer_gap), (20.0, 10.0));
    assert!(!layout.floating_snap);
    assert_eq!(next.appearance.corner_radius, 5.0);
}

/// What a build before `Overrides` wrote, each key where it was.
#[test]
fn a_session_of_an_older_build_reads() {
    let mut desk = Desk::of(FILE);
    let mut session: serde_json::Value =
        serde_json::from_slice(&desk.shell.session_snapshot()).unwrap();
    session["wm_settings"] = serde_json::json!({
        "wallpaper": ["#204060", "solid_color"],
        "inner_gap": 7.0, "outer_gap": null, "side_gaps": { "top": 4.0 },
        "workspace_gaps": { "2": { "inner": 1.0 }, "3": { "outer": 2.0, "top": 2.0 } },
        "settings": ["corner_radius 8"], "hide_cursor": { "after_ms": 500 },
        "input": [["*", { "xkb_layout": "de" }]],
        "floating_snap": false, "hide_lone_tab": true, "look": "win31",
        "title_colors": [], "window_rules": [{ "app_id": "x", "floating": true }],
        "binding_mode": "m", "unplugged_off": ["DP-1"], "private_layers": { "bar": true },
    });
    let glass = poise_types::LayerEffects::default();
    session["layer_effects"] = serde_json::json!([["dock", glass]]);
    let bytes = serde_json::to_vec(&session).unwrap();
    desk.shell
        .restore_session(&mut desk.eng, &bytes, &mut desk.fx);
    let (config, wm) = (&desk.shell.config, &desk.shell.wm);
    assert_eq!(
        (config.layout.inner_gap, config.layout.outer_gap),
        (7.0, 0.0)
    );
    assert_eq!(config.layout.side_gaps.top, Some(4.0));
    assert_eq!(config.workspace_gaps["3"].sides.top, Some(2.0));
    assert!(!wm.snap.enabled && wm.hide_lone_tab);
    assert_eq!(config.appearance.corner_radius, 8.0);
    assert_eq!(config.appearance.look, LookKind::Retro);
    assert_eq!(wm.window_rules.len(), 2);
    assert_eq!(wm.active_binding_mode, "m");
    assert_eq!(wm.output_powered_off.len(), 1);
    assert_eq!(wm.private_layers().count(), 1);
    assert!(wm.layer_effects.contains_key("dock"));
    assert_eq!(desk.shell.engine.input.xkb_layout, "de");
    assert_eq!(desk.shell.engine.input.hide_cursor.after_ms, Some(500));
    desk.wm_agrees();
}

#[test]
fn a_reload_leads_out_of_a_mode_that_is_gone() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), FILE).unwrap();
    let config = PoiseConfig::load_file(file.path()).unwrap();
    let mut desk = Desk::new(config, Some(file.path().to_owned()));
    desk.run("mode m").unwrap();
    std::fs::write(file.path(), "bindsym x nop\n").unwrap();
    desk.reload();
    assert_eq!(desk.shell.wm.active_binding_mode, "default");
}

/// With an error in the file, what commands set stays as well.
#[test]
fn a_reload_of_a_wrong_file_changes_nothing() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), FILE).unwrap();
    let config = PoiseConfig::load_file(file.path()).unwrap();
    let mut desk = Desk::new(config, Some(file.path().to_owned()));
    desk.run("corner_radius 5; mode m").unwrap();
    let before = desk.facts();
    std::fs::write(file.path(), "corner_radius 200\n").unwrap();
    desk.reload();
    assert_same(&desk.facts(), &before, "the settings");
}

/// `reload` is done after the line that it is in, as in sway: nothing of the line outlives it.
#[test]
fn a_reload_comes_after_its_line() {
    for command in [
        "corner_radius 5",
        "gaps inner all set 30",
        "hide_lone_tab on",
    ] {
        for line in [
            format!("reload; {command}"),
            format!("{command}; reload"),
            format!("reload; input * xkb_layout de; {command}"),
        ] {
            let mut desk = Desk::of(FILE);
            let before = desk.facts();
            desk.run(&line).unwrap();
            assert_same(&desk.facts(), &before, &line);
            desk.laid_out(&line);
        }
    }
}

/// The same words as `--check-config`, and nothing changes.
#[test]
fn a_command_with_a_wrong_value_fails() {
    for (line, wanted) in [
        (
            "corner_radius 200",
            "corner_radius 200: must be 0 to 99, keeping 12",
        ),
        (
            "floating_snap maybe",
            "floating_snap maybe: must be on or off, keeping on",
        ),
        (
            "poise_edge open_scale 2",
            "poise_edge open_scale 2: must be 0.5 to 1, keeping 0.96",
        ),
        (
            "poise_edge animation open 0",
            "poise_edge animation open 0: must be off, or 1 to 5000 ms, keeping 300",
        ),
        (
            "blur_passes 11",
            "blur_passes 11: must be a whole number from 0 to 10, keeping 3",
        ),
        ("border pixel 21", "border pixel 21: must be 0 to 20"),
        (
            "opacity 1.1",
            "opacity 1.1: must be `[set|plus|minus]` with 0 to 1",
        ),
        ("dim_inactive 2", "dim_inactive 2: must be 0 to 1"),
        ("poise_edge glow 3", ""),
        ("gaps inner all set 501", "keeping 6"),
        ("gaps around all set 1", ""),
    ] {
        let mut desk = Desk::of(FILE);
        let before = desk.facts();
        let said = desk.run(line).expect_err(line);
        assert!(said.contains(wanted), "{said}");
        assert_same(&desk.facts(), &before, line);
        assert_eq!(desk.shell.runtime_settings(), RuntimeSettings::default());
    }
    let mut desk = Desk::of(FILE);
    desk.run("corner_radius 5").unwrap();
    let said = desk.run("corner_radius -1").unwrap_err();
    assert!(said.ends_with("keeping 5"), "{said}");
}

/// Colours alone lay nothing out, also the first ones: agents would hear of a layout that did not
/// change.
#[test]
fn colours_move_nothing() {
    for file in [FILE, ""] {
        let mut desk = Desk::of(file);
        let before = desk.shell.wm.layout_rev;
        desk.run("client.focused #00ff00 #00ff00 #000000; seat * hide_cursor 500")
            .unwrap();
        assert_eq!(desk.shell.wm.layout_rev, before, "{file}");
        let titles = desk.shell.edge().unwrap().config.titles.unwrap();
        assert_eq!(titles.focused.child_border.g, 1.0);
    }
}

/// A command that the WM lays out for itself is not laid out again by the shell.
#[test]
fn a_command_lays_out_once() {
    for command in [
        "gaps inner all set 30",
        "hide_lone_tab on",
        "floating_snap off",
    ] {
        let mut desk = Desk::of(FILE);
        let mut alone = desk.shell.wm.clone();
        alone.run_commands(command);
        desk.run(command).unwrap();
        assert_eq!(desk.shell.wm.layout_rev, alone.layout_rev, "{command}");
    }
}

/// The next layout is one of those that the line set.
#[test]
fn a_switch_of_layout_comes_after_the_layouts() {
    let mut desk = Desk::of(FILE);
    desk.fx.drain().for_each(drop);
    desk.run("input * xkb_layout \"us,se\"; input * xkb_switch_layout next")
        .unwrap();
    let effects: Vec<_> = desk.fx.drain().collect();
    let first = |is: fn(&Effect) -> bool| effects.iter().position(is).unwrap();
    let layouts = first(|e| matches!(e, Effect::Configure(c) if c.input.xkb_layout == "us,se"));
    assert!(layouts < first(|e| matches!(e, Effect::SwitchLayout { .. })));
}

/// An older build takes any `workspace_gaps`, also none, for all that there are.
#[test]
fn gaps_that_no_command_named_are_not_handed_over() {
    let mut desk = Desk::of(FILE);
    let handed = |desk: &Desk| {
        let session = desk.shell.session_snapshot();
        let session: serde_json::Value = serde_json::from_slice(&session).unwrap();
        !session["wm_settings"]["workspace_gaps"].is_null()
    };
    assert!(!handed(&desk));
    desk.run("workspace 2 gaps outer -4").unwrap();
    assert!(handed(&desk));
}

/// `--look` wins over the file, also when that is read again.
#[test]
fn the_look_of_the_command_line_outlives_a_reload() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let path = file.path().to_owned();
    std::fs::write(&path, "poise_look edge\n").unwrap();
    let mut config = PoiseConfig::load_file(&path).unwrap();
    config.appearance.look = LookKind::Retro;
    let mut desk = Desk::new(config, Some(path));
    desk.shell.look_asked = Some(LookKind::Retro);
    for text in ["poise_look edge\n", "corner_radius 5\npoise_look edge\n"] {
        std::fs::write(file.path(), text).unwrap();
        desk.reload();
        assert_eq!(desk.shell.config.appearance.look, LookKind::Retro);
        assert!(desk.shell.edge().is_none());
    }
}

/// The look must not wake while a live switch holds it.
#[test]
fn nothing_moves_while_the_apps_come_back() {
    let mut desk = Desk::of(FILE);
    desk.shell.animate_after_restore = Some(true);
    desk.shell.set_animate_layout(false);
    desk.run("corner_radius 5").unwrap();
    assert!(!desk.shell.animates_layout());
    desk.run("animation_duration_ms 0").unwrap();
    assert_eq!(desk.shell.animate_after_restore, Some(false));
}

/// The engine hears of the settings that are its own.
#[test]
fn the_engine_gets_what_commands_set() {
    let mut desk = Desk::of(FILE);
    desk.fx.drain().for_each(drop);
    desk.run("output * bg #ff0000 solid_color; animation_duration_ms 0")
        .unwrap();
    let effects: Vec<_> = desk.fx.drain().collect();
    let red = poise_types::Wallpaper::Color([255, 0, 0]);
    let shows = |e: &Effect| matches!(e, Effect::Wallpaper(Some(w)) if *w == red);
    assert!(effects.iter().any(shows));
    let configured = effects.iter().filter_map(|e| match e {
        Effect::Configure(config) => Some(config.crossfade_ms),
        _ => None,
    });
    assert_eq!(configured.collect::<Vec<_>>(), [None], "once for the line");
}
