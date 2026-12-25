//! What commands changed in the shell since the config was read, so that the next Poise under
//! `poise-host` goes on with it (`docs/LIVE_SWITCH.md`, "What survives").
//!
//! Only differences from the config are kept: a setting that nobody touched comes from the config
//! that the next Poise reads, so an edited config still counts after an upgrade. A config reload
//! drops what it drops without a switch; nothing here changes that.
//!
//! Settings of windows and workspaces (a layout engine, `blur`, `poise_window_scale`,
//! `workspace_transform`) are part of the tree, in [`poise_wm::WmSession`].

use std::collections::BTreeSet;

use poise_shell::config::or_default;
use poise_shell::{Effect, Effects, Engine};
use poise_types::{LookKind, TitleClass, TitleColors, Wallpaper};
use poise_wm::{WindowRule, WmState};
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
            inner_gap: changed(wm.inner_gap, config.layout.inner_gap.max(0.0)),
            outer_gap: changed(wm.outer_gap, config.layout.outer_gap.max(0.0)),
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
            unplugged_off: wm.output_powered_off.clone(),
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
        let unplugged: Vec<String> = settings
            .unplugged_off
            .into_iter()
            .filter(|name| self.wm.find_output_by_name(name).is_none())
            .collect();
        self.wm.output_powered_off.extend(unplugged);
        if let Some(hide) = settings.hide_lone_tab {
            events.extend(self.wm.set_hide_lone_tab(hide));
        }
        if settings.inner_gap.is_some() || settings.outer_gap.is_some() {
            let inner = settings.inner_gap.unwrap_or(self.wm.inner_gap);
            let outer = settings.outer_gap.unwrap_or(self.wm.outer_gap);
            events.extend(self.wm.set_gaps(inner, outer));
        }
        self.handle_wm_events(eng, events, fx);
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
}
