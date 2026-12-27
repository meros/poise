//! What commands changed in the shell since the config was read, so that the next Poise under
//! `poise-host` goes on with it (`docs/LIVE_SWITCH.md`, "What survives").
//!
//! Only differences from the config are kept: a setting that nobody touched comes from the config
//! that the next Poise reads, so an edited config still counts after an upgrade. A config reload
//! drops what it drops without a switch; nothing here changes that.
//!
//! Settings of windows and workspaces (a layout engine, `blur`, `poise_window_scale`,
//! `workspace_transform`) are part of the tree, in [`poise_wm::WmSession`].

use std::collections::{BTreeMap, BTreeSet};

use poise_config::DeviceSettings;
use poise_shell::config::or_default;
use poise_shell::input_settings::{InputChange, add_command};
use poise_shell::{Effect, Effects, Engine};
use poise_types::{HideCursor, LookKind, Setting, TitleClass, TitleColors, Wallpaper};
use poise_wm::{OutputRef, OwnGaps, SideGaps, WindowRule, WmState};
use serde::{Deserialize, Serialize, Serializer};
use tracing::warn;

use crate::ShellI3;

/// Every field is read by itself: a value that another build wrote differently is left out, and
/// costs neither the other settings nor the windows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RuntimeSettings {
    /// `output <name> bg <source> <mode>`.
    #[serde(deserialize_with = "or_default")]
    wallpaper: Option<(String, String)>,
    #[serde(deserialize_with = "or_default")]
    inner_gap: Option<f32>,
    #[serde(deserialize_with = "or_default")]
    outer_gap: Option<f32>,
    /// `gaps top` and the like.
    #[serde(deserialize_with = "or_default")]
    side_gaps: Option<SideGaps>,
    /// `workspace <name> gaps`.
    #[serde(deserialize_with = "or_default")]
    workspace_gaps: Option<BTreeMap<String, OwnGaps>>,
    /// Settings of the look, as the commands that set them.
    #[serde(deserialize_with = "those_that_read")]
    settings: Vec<Setting>,
    /// `seat <name> hide_cursor`.
    #[serde(deserialize_with = "or_default")]
    hide_cursor: HideCursor,
    /// `input` commands.
    #[serde(deserialize_with = "or_default")]
    input: Vec<(String, DeviceSettings)>,
    #[serde(deserialize_with = "or_default")]
    floating_snap: Option<bool>,
    #[serde(deserialize_with = "or_default")]
    hide_lone_tab: Option<bool>,
    /// `poise_look` as a command.
    #[serde(deserialize_with = "or_default", serialize_with = "look_for_any_build")]
    pub(crate) look: Option<LookKind>,
    /// `client.<class>` as commands.
    #[serde(deserialize_with = "or_default")]
    title_colors: Vec<(TitleClass, TitleColors)>,
    /// `for_window` commands.
    #[serde(deserialize_with = "or_default")]
    window_rules: Vec<WindowRule>,
    /// `None` is `default`.
    #[serde(deserialize_with = "or_default")]
    binding_mode: Option<String>,
    /// Outputs that were powered off when they were unplugged: they come back dark.
    #[serde(deserialize_with = "or_default")]
    unplugged_off: BTreeSet<String>,
    /// `poise_private_layer` as commands.
    #[serde(deserialize_with = "or_default")]
    private_layers: BTreeMap<String, bool>,
}

/// The settings of a list that this build knows too.
fn those_that_read<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<Setting>, D::Error> {
    let lines: Vec<String> = or_default(from)?;
    let read = |line: String| {
        Setting::try_from(line)
            .inspect_err(|err| warn!("a setting of the last Poise is left out: {err}"))
            .ok()
    };
    Ok(lines.into_iter().filter_map(read).collect())
}

/// The look by the name that older builds know too.
#[allow(clippy::ref_option)] // what serde calls
fn look_for_any_build<S: Serializer>(look: &Option<LookKind>, out: S) -> Result<S::Ok, S::Error> {
    look.map(LookKind::handover_name).serialize(out)
}

fn changed(now: f32, config: f32) -> Option<f32> {
    ((now - config).abs() > f32::EPSILON).then_some(now)
}

impl ShellI3 {
    /// What differs from the config now.
    pub(crate) fn runtime_settings(&self) -> RuntimeSettings {
        let config = &self.config;
        let wm = &self.wm;
        RuntimeSettings {
            wallpaper: self.background_set.clone(),
            inner_gap: changed(wm.inner_gap, config.layout.inner_gap),
            outer_gap: changed(wm.outer_gap, config.layout.outer_gap),
            side_gaps: (wm.side_gaps != config.layout.side_gaps).then_some(wm.side_gaps),
            workspace_gaps: (wm.workspace_gaps != config.workspace_gaps)
                .then(|| wm.workspace_gaps.clone()),
            settings: self.settings_set.clone(),
            hide_cursor: self.hide_cursor_set,
            input: self.input_set.clone(),
            floating_snap: (wm.snap.enabled != config.layout.floating_snap)
                .then_some(wm.snap.enabled),
            hide_lone_tab: (wm.hide_lone_tab != config.appearance.hide_lone_tab)
                .then_some(wm.hide_lone_tab),
            look: Some(self.running_look()).filter(|&look| look != config.appearance.look),
            title_colors: {
                let own = config.appearance.titles;
                let set = self.title_colors_set.iter().copied();
                set.filter(|(class, c)| own.is_none_or(|own| own.colors(*class) != c))
                    .collect()
            },
            window_rules: added_rules(wm, &config.window_rules),
            binding_mode: (wm.active_binding_mode != "default")
                .then(|| wm.active_binding_mode.clone()),
            unplugged_off: wm
                .output_powered_off
                .iter()
                .map(|o| o.port.clone())
                .collect(),
            private_layers: wm.private_layers.commands.clone(),
        }
    }

    /// Go on with the settings of the last Poise. Call this before the windows return, whose rules
    /// must not run again.
    pub(crate) fn restore_runtime_settings(
        &mut self,
        eng: &mut dyn Engine,
        settings: RuntimeSettings,
        fx: &mut Effects,
    ) {
        if let Some((source, mode)) = settings.wallpaper {
            self.set_background(&source, &mode, fx);
        }
        for (class, colors) in settings.title_colors {
            self.set_title_colors(class, colors);
        }
        let mut events = Vec::new();
        if let Some(look) = settings.look {
            events.extend(self.change_look(look));
        }
        events.extend(self.change_settings(settings.settings));
        if !settings.hide_cursor.is_default() {
            self.set_hide_cursor(settings.hide_cursor, fx);
        }
        if !settings.input.is_empty() {
            self.input_set = settings.input;
            self.configure_engine(fx);
        }
        if let Some(on) = settings.floating_snap {
            self.wm.snap.enabled = on;
        }
        for mut rule in settings.window_rules {
            // The config may have it by now.
            if !self.wm.window_rules.contains(&rule) {
                rule.precompile();
                self.wm.window_rules.push(rule);
            }
        }
        if let Some(mode) = settings.binding_mode {
            // Without a binding for it, no key would lead out of the mode.
            if self.keymap.bindings.iter().any(|b| b.mode == mode) {
                self.wm.active_binding_mode = mode;
            } else {
                warn!(%mode, "the config has no such binding mode now; back to the default one");
            }
        }
        // One that was plugged in meanwhile is lit already.
        let unplugged: Vec<OutputRef> = settings
            .unplugged_off
            .into_iter()
            .filter(|name| self.wm.find_output_by_name(name).is_none())
            .map(OutputRef::port)
            .collect();
        self.wm.output_powered_off.extend(unplugged);
        if let Some(hide) = settings.hide_lone_tab {
            events.extend(self.wm.set_hide_lone_tab(hide));
        }
        let wm = &mut self.wm;
        wm.private_layers.commands = settings.private_layers;
        wm.inner_gap = settings.inner_gap.unwrap_or(wm.inner_gap);
        wm.outer_gap = settings.outer_gap.unwrap_or(wm.outer_gap);
        wm.side_gaps = settings.side_gaps.unwrap_or(wm.side_gaps);
        if let Some(named) = settings.workspace_gaps {
            wm.workspace_gaps = named;
        }
        events.extend(wm.relayout_all());
        self.handle_wm_events(eng, events, fx);
    }

    /// `seat <name> hide_cursor` as a command: it holds until a reload.
    pub(crate) fn set_hide_cursor(&mut self, set: HideCursor, fx: &mut Effects) {
        self.hide_cursor_set = self.hide_cursor_set.with(set);
        self.configure_engine(fx);
    }

    fn configure_engine(&mut self, fx: &mut Effects) {
        self.refresh_engine_config();
        fx.push(Effect::Configure(Box::new(self.engine.clone())));
    }

    /// `input <selector> ...`: a setting holds until a reload.
    pub(crate) fn change_input(
        &mut self,
        eng: &mut dyn Engine,
        selector: &str,
        change: &InputChange,
        fx: &mut Effects,
    ) {
        let selector = selector.to_owned();
        match change {
            InputChange::Set(set) => {
                add_command(&mut self.input_set, selector, set.as_ref().clone());
            }
            InputChange::ToggleEvents(modes) => {
                let mut devices = eng.input_devices();
                devices.retain(|d| d.is_named_by(&selector));
                // A keyboard with a mouse in it is there twice.
                devices.dedup_by(|a, b| a.identifier == b.identifier);
                for device in devices {
                    let now = modes.iter().position(|m| Some(*m) == device.set.events);
                    let next = now.map_or(0, |at| (at + 1) % modes.len());
                    let set = DeviceSettings {
                        events: Some(modes[next]),
                        ..DeviceSettings::default()
                    };
                    add_command(&mut self.input_set, device.identifier, set);
                }
            }
            InputChange::SwitchLayout(step) => {
                let step = *step;
                fx.push(Effect::SwitchLayout { selector, step });
                return;
            }
        }
        self.configure_engine(fx);
    }

    /// `output ... bg <source> <mode>`: stays until a reload brings another wallpaper.
    pub(crate) fn set_background(&mut self, source: &str, mode: &str, fx: &mut Effects) {
        self.background_set = Some((source.to_owned(), mode.to_owned()));
        fx.push(Effect::Wallpaper(Wallpaper::from_background(source, mode)));
    }
}

/// The rules that `for_window` commands put after those of the config.
fn added_rules(wm: &WmState, config: &[WindowRule]) -> Vec<WindowRule> {
    wm.window_rules
        .get(config.len()..)
        .unwrap_or_default()
        .to_vec()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_setting_that_does_not_fit_costs_only_itself() {
        let read: RuntimeSettings = serde_json::from_value(json!({
            "inner_gap": 7.0,
            "outer_gap": "wide",
            "floating_snap": false,
            "window_rules": [{ "floating": "sideways" }],
            "from_the_future": 1,
        }))
        .unwrap();
        assert_eq!(
            read,
            RuntimeSettings {
                inner_gap: Some(7.0),
                floating_snap: Some(false),
                ..RuntimeSettings::default()
            }
        );
    }

    /// Retro travels as `win31`, which builds up to 0.9.0 know, and is read by both names.
    #[test]
    fn retro_travels_by_its_old_name() {
        let retro = RuntimeSettings {
            look: Some(LookKind::Retro),
            ..RuntimeSettings::default()
        };
        assert_eq!(serde_json::to_value(&retro).unwrap()["look"], "win31");
        for name in ["win31", "retro"] {
            let read: RuntimeSettings = serde_json::from_value(json!({ "look": name })).unwrap();
            assert_eq!(read, retro, "{name}");
        }
    }

    /// A build from before 0.9 may hand over the look that is gone.
    #[test]
    fn the_look_that_is_gone_becomes_edge() {
        let read: RuntimeSettings =
            serde_json::from_value(json!({ "inner_gap": 7.0, "look": "fx" })).unwrap();
        assert_eq!(
            read,
            RuntimeSettings {
                inner_gap: Some(7.0),
                look: Some(LookKind::Edge),
                ..RuntimeSettings::default()
            }
        );
    }

    #[test]
    fn settings_that_another_build_knows_are_left_out() {
        let read: RuntimeSettings = serde_json::from_value(json!({
            "settings": ["corner_radius 8", "sparkle 3", "blur_passes 99", "poise_edge lines off"],
            "side_gaps": { "top": 3.0 },
        }))
        .unwrap();
        assert_eq!(
            read.settings,
            [Setting::CornerRadius(8.0), Setting::Lines(false)]
        );
        assert_eq!(read.side_gaps.and_then(|s| s.top), Some(3.0));
    }

    const FILE: &str = "gaps inner 6\ngaps top 3\nworkspace 2 gaps inner 1\ncorner_radius 12\n\
                        client.focused #ff0000 #ff0000 #ffffff\n";

    /// A shell with [`FILE`], and the file.
    fn shell() -> (ShellI3, tempfile::NamedTempFile) {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), FILE).unwrap();
        let config = poise_config::PoiseConfig::load_file(file.path()).unwrap();
        let mut shell = ShellI3::new(config, Some(file.path().to_owned()), true);
        let screen = poise_math::Rect::new(0.0, 0.0, 1000.0, 600.0);
        shell.wm.add_output("A", screen, 1.0);
        shell.wm.open_window("one", "app");
        (shell, file)
    }

    /// Run `line` as `swaymsg` does, and what the shell does with it. What it answers.
    fn run(shell: &mut ShellI3, line: &str) -> Result<(), String> {
        let (events, results) = shell.wm.run_commands(line);
        for event in events {
            match event {
                poise_wm::WmEvent::SettingRequested(setting) => {
                    shell.change_settings(vec![*setting]);
                }
                poise_wm::WmEvent::TitleColorsRequested(class, colors) => {
                    shell.set_title_colors(class, colors);
                }
                _ => {}
            }
        }
        for result in results {
            result.map_err(|err| err.to_string())?;
        }
        Ok(())
    }

    /// What the settings are now, and all that the look and the layout have of them.
    fn state(shell: &ShellI3) -> String {
        let edge = &shell.edge().expect("the look edge").config;
        let wm = &shell.wm;
        let gaps = (wm.inner_gap, wm.outer_gap, wm.side_gaps, &wm.workspace_gaps);
        let own: Vec<_> = wm.workspaces.values().map(|w| w.gaps).collect();
        format!(
            "{edge:?} {gaps:?} {own:?} {} {:?} {:?} {} {:?}",
            wm.border_width,
            wm.floating_border_width,
            wm.floating_border,
            wm.smart_corner_radius,
            wm.settings_now
        )
    }

    /// Every setting as a command: it counts at once, and a reload brings the file's back.
    #[test]
    fn a_command_holds_until_a_reload() {
        for line in [
            "default_border pixel 7",
            "default_floating_border pixel 0",
            "default_floating_border normal 2",
            "corner_radius 3",
            "smart_corner_radius on",
            "blur_xray on",
            "blur_passes 1",
            "blur_radius 1",
            "blur_noise 1",
            "blur_brightness 2",
            "blur_contrast 2",
            "blur_saturation 2",
            "shadow_blur_radius 9",
            "shadow_offset 1 2",
            "shadow_color #ff0000",
            "shadow_inactive_color #ff0000",
            "default_dim_inactive 0.5",
            "dim_inactive_colors.unfocused #0000ff",
            "dim_inactive_colors.urgent #0000ff",
            "font pango:Sans Medium 14",
            "title_align right",
            "titlebar_padding 9 9",
            "animation_duration_ms 0",
            "poise_edge lone_ring on",
            "poise_edge next_window always",
            "poise_edge lines off",
            "poise_edge tone light",
            "poise_edge corner_shape 5",
            "poise_edge shadows_under all",
            "poise_edge tabs solid",
            "poise_edge open_scale 0.5",
            "poise_edge animation open off",
            "poise_edge animation close 90",
            "poise_edge animation move 90",
            "poise_edge animation ring off",
            "gaps inner all plus 5",
            "gaps left all set 30",
            "gaps outer current set 30",
            "workspace 1 gaps outer -4",
        ] {
            let (mut shell, _file) = shell();
            let before = state(&shell);
            run(&mut shell, line).expect(line);
            assert_ne!(state(&shell), before, "{line} did nothing");
            // The colours of a command, and the setting of one, hold beside each other.
            run(&mut shell, "client.focused #00ff00 #00ff00 #ffffff").unwrap();
            run(&mut shell, "poise_edge lines on").unwrap();
            let titles = shell.edge().unwrap().config.titles.unwrap();
            assert_eq!(titles.focused.child_border.g, 1.0, "{line}");
            let _ = shell.reload_config(None);
            assert_eq!(state(&shell), before, "{line}: a reload goes back");
            assert_eq!(shell.runtime_settings(), RuntimeSettings::default());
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
        ] {
            let (mut shell, _file) = shell();
            let before = state(&shell);
            let said = run(&mut shell, line).expect_err(line);
            assert!(said.contains(wanted), "{said}");
            assert_eq!(state(&shell), before, "{line}");
        }
        let (mut shell, _file) = shell();
        run(&mut shell, "corner_radius 5").unwrap();
        let said = run(&mut shell, "corner_radius -1").unwrap_err();
        assert!(said.ends_with("keeping 5"), "{said}");
        for line in [
            "poise_edge glow 3",
            "gaps inner all set 501",
            "gaps around all set 1",
        ] {
            let before = state(&shell);
            run(&mut shell, line).expect_err(line);
            assert_eq!(state(&shell), before, "{line}");
        }
    }

    #[test]
    fn a_reload_keeps_what_the_file_says_new() {
        let (mut shell, file) = shell();
        run(&mut shell, "corner_radius 5; default_dim_inactive 0.5").unwrap();
        std::fs::write(file.path(), "corner_radius 30\n").unwrap();
        let _ = shell.reload_config(None);
        let edge = &shell.edge().unwrap().config;
        assert_eq!((edge.corner_radius, edge.edge.dim.amount), (30.0, 0.0));
    }

    /// `animation_duration_ms` as a command must not wake the look while a live switch holds it.
    #[test]
    fn nothing_moves_while_the_apps_come_back() {
        let (mut shell, _file) = shell();
        shell.animate_after_restore = Some(true);
        shell.set_animate_layout(false);
        shell.change_settings(vec![Setting::CornerRadius(5.0)]);
        assert!(!shell.animates_layout());
        shell.change_settings(vec![Setting::AnimationDuration(0.0)]);
        assert_eq!(shell.animate_after_restore, Some(false));
    }
}
