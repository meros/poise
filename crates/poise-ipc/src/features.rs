//! What Poise can do beyond sway, for a panel that asks: `poise_features` in `GET_VERSION`.
//!
//! docs/PANELS.md says what each name promises. A name never changes its meaning: what is new gets
//! a new name, and a name that goes away was not kept.

use std::sync::OnceLock;

/// Every name, in the order of the page.
pub const FEATURES: [&str; 16] = [
    "layer_effects",
    "liquid_glass",
    "tab_strip",
    "part_styles",
    "title_styles",
    "reduced_motion",
    "lock_fade",
    "private_windows",
    "config_event",
    "input_commands",
    "pins",
    "workspace_switcher",
    "window_switcher",
    "window_switcher_row",
    "news_event",
    "put_away_marks",
];

static WITHOUT: OnceLock<Vec<String>> = OnceLock::new();

/// Tests only: let this process answer like a build that does not have these yet.
#[doc(hidden)]
pub fn pretend_without(names: Vec<String>) {
    let _ = WITHOUT.set(names);
}

/// The names this build answers with.
#[must_use]
pub fn features() -> Vec<String> {
    let without = WITHOUT.get().map_or(&[][..], Vec::as_slice);
    FEATURES
        .iter()
        .map(|name| (*name).to_owned())
        .filter(|name| !without.contains(name))
        .collect()
}
