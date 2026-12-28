//! What a session has beside the windows: what commands set over the config
//! ([`poise_wm::Overrides`]), and what is so now without being a setting. The next Poise under
//! `poise-host` goes on with it (`docs/LIVE_SWITCH.md`, "What survives").

use std::collections::BTreeSet;

use poise_config::DeviceSettings;
use poise_shell::config::or_default;
use poise_shell::input_settings::{InputChange, add_command};
use poise_shell::{Effect, Effects, Engine};
use poise_types::Setting;
use poise_wm::{OutputRef, Overrides};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::ShellI3;

/// Every field is read by itself, as those of [`Overrides`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RuntimeSettings {
    #[serde(flatten)]
    pub(crate) overrides: Overrides,
    /// `None` is `default`.
    #[serde(deserialize_with = "or_default")]
    binding_mode: Option<String>,
    /// Outputs that were powered off when they were unplugged: they come back dark.
    #[serde(deserialize_with = "or_default")]
    unplugged_off: BTreeSet<String>,
    /// How builds up to 0.10.0 wrote these two settings.
    #[serde(deserialize_with = "or_default", skip_serializing)]
    floating_snap: Option<bool>,
    #[serde(deserialize_with = "or_default", skip_serializing)]
    hide_lone_tab: Option<bool>,
}

impl ShellI3 {
    pub(crate) fn runtime_settings(&self) -> RuntimeSettings {
        let mode = &self.wm.active_binding_mode;
        let off = self.wm.output_powered_off.iter();
        RuntimeSettings {
            overrides: self.wm.overrides.clone(),
            binding_mode: (mode != "default").then(|| mode.clone()),
            unplugged_off: off.map(|o| o.port.clone()).collect(),
            ..RuntimeSettings::default()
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
        self.wm.overrides = settings.overrides;
        let old = [
            settings.floating_snap.map(Setting::FloatingSnap),
            settings.hide_lone_tab.map(Setting::HideLoneTab),
        ];
        for setting in old.into_iter().flatten() {
            self.wm.overrides.set(setting);
        }
        if let Some(mode) = settings.binding_mode {
            // Without a binding for it, no key would lead out of the mode.
            if self.wm.binding_modes.contains(&mode) {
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
        let events = self.apply_settings(false, fx);
        self.handle_wm_events(eng, events, fx);
    }

    /// `input <selector> ...`. Whether it changed a setting.
    pub(crate) fn change_input(
        &mut self,
        eng: &mut dyn Engine,
        selector: &str,
        change: &InputChange,
        fx: &mut Effects,
    ) -> bool {
        let selector = selector.to_owned();
        let commands = &mut self.wm.overrides.input;
        match change {
            InputChange::Set(set) => add_command(commands, selector, set.as_ref().clone()),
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
                    add_command(commands, device.identifier, set);
                }
            }
            InputChange::SwitchLayout(step) => {
                let step = *step;
                fx.push(Effect::SwitchLayout { selector, step });
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use poise_types::LookKind;
    use serde_json::json;

    use super::*;

    fn having(overrides: Overrides) -> RuntimeSettings {
        RuntimeSettings {
            overrides,
            ..RuntimeSettings::default()
        }
    }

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
                floating_snap: Some(false),
                ..having(Overrides {
                    inner_gap: Some(7.0),
                    ..Overrides::default()
                })
            }
        );
    }

    /// Retro travels as `win31`, which builds up to 0.9.0 know, and is read by both names.
    #[test]
    fn retro_travels_by_its_old_name() {
        let retro = having(Overrides {
            look: Some(LookKind::Retro),
            ..Overrides::default()
        });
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
            having(Overrides {
                inner_gap: Some(7.0),
                look: Some(LookKind::Edge),
                ..Overrides::default()
            })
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
            read.overrides.settings,
            [Setting::CornerRadius(8.0), Setting::Lines(false)]
        );
        assert_eq!(read.overrides.side_gaps.and_then(|s| s.top), Some(3.0));
    }
}
