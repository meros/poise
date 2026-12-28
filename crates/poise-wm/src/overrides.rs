//! What commands set over the config ([`WmState::overrides`](crate::WmState::overrides)), until a
//! `reload`. The one answer to "what did a command change?": the settings that count are the
//! config's with these over them, and a live switch carries these alone, so that an edited config
//! still counts after it (`docs/LIVE_SWITCH.md`).
//!
//! Settings of windows and workspaces (a layout engine, `blur`, `gaps ... current`) are part of
//! the tree, in [`crate::WmSession`].

use std::collections::BTreeMap;

use poise_shell::DeviceSettings;
use poise_shell::config::or_default;
use poise_types::{
    HideCursor, LayerEffects, LookKind, PartStyles, Setting, TitleClass, TitleColors,
};
use serde::{Deserialize, Serialize, Serializer};
use tracing::warn;

use crate::gaps::{OwnGaps, SideGaps};
use crate::tree::WindowRule;

/// Every field is read by itself: a value that another build wrote differently is left out, and
/// costs neither the other settings nor the windows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overrides {
    /// `output <name> bg <source> <mode>`.
    #[serde(deserialize_with = "or_default")]
    pub wallpaper: Option<(String, String)>,
    #[serde(deserialize_with = "or_default")]
    pub inner_gap: Option<f32>,
    #[serde(deserialize_with = "or_default")]
    pub outer_gap: Option<f32>,
    /// `gaps top` and the like: all sides, as they are together.
    #[serde(deserialize_with = "or_default")]
    pub side_gaps: Option<SideGaps>,
    /// `workspace <name> gaps`. Builds up to 0.10.0 drop the config's for any that they read.
    #[serde(
        deserialize_with = "or_default",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub workspace_gaps: BTreeMap<String, OwnGaps>,
    /// One of each name, as the lines that set them.
    #[serde(deserialize_with = "those_that_read")]
    pub settings: Vec<Setting>,
    /// `seat <name> hide_cursor`.
    #[serde(deserialize_with = "or_default")]
    pub hide_cursor: HideCursor,
    /// `input` commands, in order.
    #[serde(deserialize_with = "or_default")]
    pub input: Vec<(String, DeviceSettings)>,
    /// `poise_look`: until the config names another look.
    #[serde(deserialize_with = "or_default", serialize_with = "look_for_any_build")]
    pub look: Option<LookKind>,
    /// `client.<class>`.
    #[serde(deserialize_with = "or_default")]
    pub title_colors: Vec<(TitleClass, TitleColors)>,
    /// `poise_style`.
    #[serde(
        deserialize_with = "or_default",
        skip_serializing_if = "PartStyles::is_empty"
    )]
    pub parts: PartStyles,
    /// `for_window`, after the rules of the config.
    #[serde(deserialize_with = "or_default")]
    pub window_rules: Vec<WindowRule>,
    /// `poise_private_layer`. A `reload` keeps them: the panel that sent them does not send them
    /// again. The config wins, so that no panel undoes what the user wrote there.
    #[serde(deserialize_with = "or_default")]
    pub private_layers: BTreeMap<String, bool>,
    /// `layer_effects`. A session has them in a place of their own.
    #[serde(skip)]
    pub layer_effects: BTreeMap<String, LayerEffects>,
}

impl Overrides {
    pub fn set(&mut self, setting: Setting) {
        self.settings.retain(|s| s.name() != setting.name());
        self.settings.push(setting);
    }

    /// `poise_reduced_motion reset`.
    pub(crate) fn reset_reduced_motion(&mut self) {
        self.settings
            .retain(|s| !matches!(s, Setting::ReducedMotion(_)));
    }

    pub(crate) fn set_title_colors(&mut self, class: TitleClass, colors: TitleColors) {
        self.title_colors.retain(|(set, _)| *set != class);
        self.title_colors.push((class, colors));
    }

    /// The config is read again, and nothing here counts any more but what is documented to.
    /// `same_look`: it names the look that it did.
    pub fn forget(&mut self, same_look: bool) {
        *self = Self {
            look: self.look.filter(|_| same_look),
            private_layers: std::mem::take(&mut self.private_layers),
            ..Self::default()
        };
    }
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
