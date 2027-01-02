//! What the protocol XML does not say about replaying an interface.
//!
//! Poise applies these rules when it builds its tables ([`crate::table`]); the host only follows what
//! it is handed. A request without a rule counts as state: its last call is replayed.

use crate::table::{Interface, Kind, MadeUp, Pair, Shell};

/// Requests that leave nothing behind.
const ONCE: &[(&str, &[&str])] = &[
    (
        "wl_surface",
        &["damage", "damage_buffer", "offset", "frame", "commit"],
    ),
    ("wl_pointer", &["set_cursor"]),
    ("wp_cursor_shape_device_v1", &["set_shape"]),
    ("wl_data_device", &["start_drag"]),
    ("xdg_toplevel_drag_v1", &["attach"]),
    ("xdg_wm_base", &["pong"]),
    ("xdg_surface", &["ack_configure"]),
    (
        "xdg_toplevel",
        &["move", "resize", "show_window_menu", "set_minimized"],
    ),
    ("xdg_popup", &["grab", "reposition"]),
    ("zwlr_layer_surface_v1", &["ack_configure", "get_popup"]),
    ("ext_session_lock_surface_v1", &["ack_configure"]),
    ("xdg_activation_v1", &["activate"]),
    (
        "zwp_text_input_v3",
        &[
            "enable",
            "disable",
            "set_surrounding_text",
            "set_text_change_cause",
            "set_content_type",
            "set_cursor_rectangle",
            "commit",
        ],
    ),
    (
        "zwp_input_method_v2",
        &[
            "commit_string",
            "set_preedit_string",
            "delete_surrounding_text",
            "commit",
        ],
    ),
    ("zwp_virtual_keyboard_v1", &["key", "modifiers"]),
    (
        "zwlr_virtual_pointer_v1",
        &[
            "motion",
            "motion_absolute",
            "button",
            "axis",
            "frame",
            "axis_source",
            "axis_stop",
            "axis_discrete",
        ],
    ),
    ("zwp_tablet_tool_v2", &["set_cursor"]),
    // The next Poise knows which screens are off, also those that somebody else changed since.
    ("zwlr_output_power_v1", &["set_mode"]),
    ("ext_workspace_manager_v1", &["commit"]),
];

const EACH: &[(&str, &[&str])] = &[
    ("wl_region", &["add", "subtract"]),
    ("wl_data_source", &["offer"]),
    ("zwp_primary_selection_source_v1", &["offer"]),
    ("zwlr_data_control_source_v1", &["offer"]),
    ("ext_data_control_source_v1", &["offer"]),
    ("zwp_linux_buffer_params_v1", &["add"]),
];

const SELECTION: &[(&str, &[&str])] = &[
    ("wl_data_device", &["set_selection"]),
    ("zwp_primary_selection_device_v1", &["set_selection"]),
    (
        "zwlr_data_control_device_v1",
        &["set_selection", "set_primary_selection"],
    ),
    (
        "ext_data_control_device_v1",
        &["set_selection", "set_primary_selection"],
    ),
];

const PER_COMMIT: &[(&str, &[&str])] = &[(
    "wp_linux_drm_syncobj_surface_v1",
    &["set_acquire_point", "set_release_point"],
)];

/// (interface, request, events that answer it)
const UNTIL: &[(&str, &str, &[&str])] = &[
    (
        "zwp_linux_buffer_params_v1",
        "create",
        &["created", "failed"],
    ),
    ("xdg_activation_token_v1", "commit", &["done"]),
];

const VALUES: &[&str] = &["wl_region", "wl_buffer", "wp_image_description_v1"];

/// Objects that end at a switch: (interface, event, its arguments).
///
/// Not `removed` of `zwp_tablet_v2` and its tools: GTK 4 (4.24.1) crashes when events of
/// the pen are still queued then, or when its cursor surface hears of a scale later. The app keeps
/// the old tablet, which stays silent, beside the one that the next Poise announces.
const CANCEL: &[(&str, &str, &[u32])] = &[
    ("wl_callback", "done", &[0]),
    ("xdg_popup", "popup_done", &[]),
    ("wp_presentation_feedback", "discarded", &[]),
    ("wp_image_description_info_v1", "done", &[]),
    ("zwlr_screencopy_frame_v1", "failed", &[]),
    ("zwlr_export_dmabuf_frame_v1", "cancel", &[0]),
    ("ext_image_copy_capture_session_v1", "stopped", &[]),
    ("ext_image_copy_capture_frame_v1", "failed", &[0]),
    ("ext_foreign_toplevel_handle_v1", "closed", &[]),
    ("zwlr_foreign_toplevel_handle_v1", "closed", &[]),
    ("ext_workspace_handle_v1", "removed", &[]),
    ("ext_workspace_group_handle_v1", "removed", &[]),
    ("zwlr_output_head_v1", "finished", &[]),
    ("zwlr_output_mode_v1", "finished", &[]),
    ("zwlr_output_configuration_v1", "cancelled", &[]),
];

const ENDS: &[(&str, &[&str])] = &[
    ("ext_session_lock_v1", &["finished"]),
    ("zwlr_layer_surface_v1", &["closed"]),
    ("zwlr_gamma_control_v1", &["failed"]),
    ("zwlr_output_power_v1", &["failed"]),
    ("wl_data_source", &["cancelled", "dnd_finished"]),
    ("zwp_primary_selection_source_v1", &["cancelled"]),
    ("zwlr_data_control_source_v1", &["cancelled"]),
    ("ext_data_control_source_v1", &["cancelled"]),
    ("zwlr_data_control_device_v1", &["finished"]),
    ("ext_data_control_device_v1", &["finished"]),
    ("zwp_input_method_v2", &["unavailable"]),
    ("wp_image_description_v1", &["failed"]),
    ("zwlr_foreign_toplevel_manager_v1", &["finished"]),
    ("ext_foreign_toplevel_list_v1", &["finished"]),
    ("ext_workspace_manager_v1", &["finished"]),
    ("zwlr_output_manager_v1", &["finished"]),
    ("poise_global_shortcuts_session_v1", &["closed"]),
];

const ONCE_EVENTS: &[(&str, &[&str])] = &[
    ("ext_session_lock_v1", &["locked"]),
    ("wp_image_description_v1", &["ready", "ready2"]),
    ("xdg_activation_token_v1", &["done"]),
];

const QUIET: &[&str] = &[
    "org_kde_kwin_server_decoration_manager",
    "wl_shm",
    "wp_color_manager_v1",
    "wp_color_representation_manager_v1",
    "zwp_linux_dmabuf_v1",
];

/// (interface, configure event, whether it has an initial commit)
const SHELLS: &[(&str, bool)] = &[
    ("xdg_surface", true),
    ("zwlr_layer_surface_v1", true),
    ("ext_session_lock_surface_v1", false),
];

struct PairRule {
    iface: &'static str,
    on: &'static str,
    off: &'static str,
    args: &'static [MadeUp],
    first: Option<(&'static str, &'static [MadeUp])>,
    then: Option<(&'static str, &'static [MadeUp])>,
}

const fn pair(
    iface: &'static str,
    on: &'static str,
    off: &'static str,
    args: &'static [MadeUp],
) -> PairRule {
    PairRule {
        iface,
        on,
        off,
        args,
        first: None,
        then: None,
    }
}

const PAIRS: &[PairRule] = {
    use MadeUp::{Same, Serial, Word};
    &[
        pair("wl_keyboard", "enter", "leave", &[Serial, Same(1)]),
        PairRule {
            then: Some(("frame", &[])),
            ..pair("wl_pointer", "enter", "leave", &[Serial, Same(1)])
        },
        pair("wl_touch", "down", "cancel", &[]),
        pair("wl_data_device", "enter", "leave", &[]),
        pair("zwp_text_input_v3", "enter", "leave", &[Same(0)]),
        PairRule {
            then: Some(("done", &[])),
            ..pair("zwp_input_method_v2", "activate", "deactivate", &[])
        },
        pair("zwp_locked_pointer_v1", "locked", "unlocked", &[]),
        pair("zwp_confined_pointer_v1", "confined", "unconfined", &[]),
        pair("ext_idle_notification_v1", "idled", "resumed", &[]),
        // A microphone that opens while a key is down must not stay open.
        pair(
            "poise_global_shortcut_v1",
            "pressed",
            "released",
            &[Same(0)],
        ),
        pair(
            "zwp_keyboard_shortcuts_inhibitor_v1",
            "active",
            "inactive",
            &[],
        ),
        pair(
            "zwp_pointer_gesture_swipe_v1",
            "begin",
            "end",
            &[Serial, Same(1), Word(1)],
        ),
        pair(
            "zwp_pointer_gesture_pinch_v1",
            "begin",
            "end",
            &[Serial, Same(1), Word(1)],
        ),
        pair(
            "zwp_pointer_gesture_hold_v1",
            "begin",
            "end",
            &[Serial, Same(1), Word(1)],
        ),
        // Before the proximity, whose frame ends both. Wine and MyPaint draw on after `up` while there
        // is pressure.
        PairRule {
            first: Some(("pressure", &[Word(0)])),
            ..pair("zwp_tablet_tool_v2", "down", "up", &[])
        },
        PairRule {
            then: Some(("frame", &[Word(0)])),
            ..pair("zwp_tablet_tool_v2", "proximity_in", "proximity_out", &[])
        },
    ]
};

fn names_for(rules: &[(&str, &'static [&'static str])], iface: &str) -> &'static [&'static str] {
    rules
        .iter()
        .find(|(i, _)| *i == iface)
        .map_or(&[], |(_, names)| names)
}

/// Every (interface, message) that a rule names, so that a test can look for mistakes. The message is
/// empty for a rule about the interface itself.
#[must_use]
pub fn named_messages() -> Vec<(&'static str, &'static str)> {
    let mut all = Vec::new();
    for rules in [ONCE, EACH, SELECTION, PER_COMMIT, ENDS, ONCE_EVENTS] {
        for (i, names) in rules {
            all.extend(names.iter().map(|n| (*i, *n)));
        }
    }
    for (i, request, answers) in UNTIL {
        all.push((i, request));
        all.extend(answers.iter().map(|n| (*i, *n)));
    }
    all.extend(CANCEL.iter().map(|(i, event, _)| (*i, *event)));
    all.extend(VALUES.iter().chain(QUIET).map(|i| (*i, "")));
    all.extend(SHELLS.iter().map(|(i, _)| (*i, "ack_configure")));
    for p in PAIRS {
        all.extend([(p.iface, p.on), (p.iface, p.off)]);
        all.extend(
            p.first
                .iter()
                .chain(&p.then)
                .map(|(event, _)| (p.iface, *event)),
        );
    }
    all
}

/// Add the rules for `i`. Rules for messages that `i` does not have are skipped.
pub fn annotate(i: &mut Interface) {
    let name = i.name.clone();
    let events = |i: &Interface, names: &[&str]| -> Vec<u16> {
        names.iter().filter_map(|n| i.event(n)).collect()
    };
    for (rules, kind) in [
        (ONCE, Kind::Once),
        (EACH, Kind::Each),
        (SELECTION, Kind::Selection),
        (PER_COMMIT, Kind::PerCommit),
    ] {
        let names = names_for(rules, &name);
        for m in i.requests.iter_mut().filter(|m| names.contains(&&*m.name)) {
            m.kind = kind.clone();
        }
    }
    for (_, request, answers) in UNTIL.iter().filter(|(n, ..)| *n == name) {
        let answers = events(i, answers);
        for m in i.requests.iter_mut().filter(|m| m.name == *request) {
            m.kind = Kind::Until(answers.clone());
        }
    }
    i.value = VALUES.contains(&&*name);
    i.quiet = QUIET.contains(&&*name);
    i.cancel = CANCEL
        .iter()
        .find(|(n, ..)| *n == name)
        .and_then(|(_, event, args)| Some((i.event(event)?, args.to_vec())));
    i.ends = events(i, names_for(ENDS, &name));
    i.once = events(i, names_for(ONCE_EVENTS, &name));
    i.shell = SHELLS
        .iter()
        .find(|(n, _)| *n == name)
        .and_then(|&(_, initial_commit)| {
            Some(Shell {
                configure: i.event("configure")?,
                ack: i.request("ack_configure")?,
                initial_commit,
            })
        });
    i.pairs = PAIRS
        .iter()
        .filter(|p| p.iface == name)
        .filter_map(|p| {
            Some(Pair {
                on: i.event(p.on)?,
                off: i.event(p.off)?,
                args: p.args.to_vec(),
                first: p
                    .first
                    .and_then(|(event, args)| Some((i.event(event)?, args.to_vec()))),
                then: p
                    .then
                    .and_then(|(event, args)| Some((i.event(event)?, args.to_vec()))),
            })
        })
        .collect();
}
