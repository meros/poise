//! What commands and clients changed in the engine since the config was read, so that the next
//! Poise under `poise-host` goes on with it (`docs/LIVE_SWITCH.md`, "What survives").
//!
//! Only differences from the config are kept: a setting that nobody touched comes from the config
//! that the next Poise reads, so an edited config still counts after an upgrade. The shell keeps
//! its own settings in its part of the snapshot (`Shell::snapshot`).

use std::collections::BTreeMap;

use poise_shell::config::{OutputConfig, or_default};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::outputs::{HdrDimming, HdrSwitch};
use crate::state::PoiseState;

/// Every field is read by itself: a value that another build wrote differently is left out, and
/// costs neither the other settings nor the windows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct EngineSettings {
    /// Mode, scale, position, transform, HDR, variable refresh and whether it is on, by connector name: from `output`
    /// commands, `wlr-output-management` clients and switch bindings.
    #[serde(deserialize_with = "or_default")]
    pub(crate) outputs: BTreeMap<String, OutputConfig>,
    /// The part of `outputs` that `wlr-output-management` clients arranged. `None` from a build
    /// that does not tell them apart.
    #[serde(deserialize_with = "or_default")]
    pub(crate) arranged: Option<BTreeMap<String, OutputConfig>>,
    /// `poise_hdr_dimming`.
    #[serde(deserialize_with = "or_default")]
    pub(crate) hdr_dimming: HdrDimming,
    /// `poise_hdr_switch`.
    #[serde(deserialize_with = "or_default")]
    pub(crate) hdr_switch: HdrSwitch,
    #[serde(deserialize_with = "or_default")]
    pub(crate) caps_lock: bool,
    /// `None` when it is as `xkb_numlock` says.
    #[serde(deserialize_with = "or_default")]
    pub(crate) num_lock: Option<bool>,
}

impl EngineSettings {
    /// The settings in the snapshot of the last Poise. What is about outputs counts before the
    /// rest: it decides how the screens light up.
    pub(crate) fn of_snapshot(snapshot: &Value) -> Self {
        snapshot
            .get("settings")
            .and_then(|s| Self::deserialize(s).ok())
            .unwrap_or_default()
    }
}

impl PoiseState {
    /// What differs from the config now.
    pub(crate) fn engine_settings(&self) -> EngineSettings {
        let locks = self.keyboard_leds.state();
        let num_lock = self.engine_config.input.xkb_numlock;
        EngineSettings {
            outputs: self.output_mgmt.lasting_overrides(),
            arranged: Some(self.output_mgmt.arranged.clone()),
            hdr_dimming: self.output_mgmt.hdr_dimming,
            hdr_switch: self.output_mgmt.hdr_switch,
            caps_lock: locks.caps == Some(true),
            num_lock: locks.num.filter(|on| *on != num_lock),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn outputs_are_read_before_the_rest_of_the_snapshot() {
        let settings = EngineSettings {
            outputs: BTreeMap::from([(
                "DP-1".to_owned(),
                OutputConfig {
                    scale: Some(1.5),
                    position: Some((0, 20)),
                    hdr: Some(true),
                    ..OutputConfig::named("DP-1".to_owned())
                },
            )]),
            hdr_dimming: HdrDimming::Panel,
            hdr_switch: HdrSwitch::Direct,
            ..EngineSettings::default()
        };
        let mut snapshot = json!({ "settings": settings });
        assert_eq!(EngineSettings::of_snapshot(&snapshot), settings);
        // A field of another build that does not fit costs only itself.
        snapshot["settings"]["num_lock"] = json!("sometimes");
        assert_eq!(EngineSettings::of_snapshot(&snapshot), settings);
        // The snapshot of a build before this one.
        assert_eq!(
            EngineSettings::of_snapshot(&json!({ "wm": {} })),
            EngineSettings::default()
        );
    }
}
