//! Words that sway knows and Poise does not take as a command: some are only for the config file,
//! some Poise does not have.

/// Words of sway and SwayFX that work as commands there and that Poise reads in the config only.
pub(super) const CONFIG_ONLY: [&str; 32] = [
    "assign",
    "bindcode",
    "bindgesture",
    "bindswitch",
    "bindsym",
    "floating_maximum_size",
    "floating_minimum_size",
    "floating_modifier",
    "focus_follows_mouse",
    "focus_on_window_activation",
    "focus_wrapping",
    "hide_edge_borders",
    "include",
    "mouse_warping",
    "no_focus",
    "poise_ai_socket",
    "poise_keep_ready",
    "poise_overview_gesture",
    "poise_strip_gesture",
    "poise_zoom_modifier",
    "set",
    "settle_hold_ms",
    "smart_borders",
    "smart_gaps",
    "titlebar_border_thickness",
    "workspace_auto_back_and_forth",
    "workspace_layout",
    "xwayland",
    "unbindcode",
    "unbindgesture",
    "unbindswitch",
    "unbindsym",
];

/// Words of sway and SwayFX, in a config or as a command, that Poise does not have.
const NOT_HERE: [&str; 22] = [
    "allow_tearing",
    "bar",
    "blur_ignore_transparent",
    "client.focused_tab_title",
    "create_output",
    "default_orientation",
    "force_display_urgency_hint",
    "force_focus_wrapping",
    "inhibit_idle",
    "max_render_time",
    "new_float",
    "new_window",
    "popup_during_fullscreen",
    "primary_selection",
    "scratchpad_minimize",
    "shadows_on_csd",
    "show_marks",
    "swaybg_command",
    "swaynag_command",
    "tiling_drag",
    "tiling_drag_threshold",
    "titlebar_separator",
];

/// Whether sway or SwayFX has the word and Poise does not.
#[must_use]
pub fn is_word_of_sway_only(word: &str) -> bool {
    NOT_HERE.contains(&word)
}

pub(super) fn config_only(word: &str) -> String {
    format!("`{word}` is read from the config file only, so change it there and reload")
}
