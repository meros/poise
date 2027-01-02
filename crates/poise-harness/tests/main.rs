//! All tests in this folder are one program. Each file is a module of it.
//!
//! One program links the compositor once. A program for each file linked it 79 times, which was
//! most of the time, memory and disk of a test build.
//!
//! One file: `cargo nextest run -p poise-harness overview::`. nextest runs every test in a process
//! of its own, so a test may set variables of its process. Plain `cargo test` would mix them.

mod activation;
mod ai_socket_setting;
mod ai_v03_control_plane;
mod ai_v04_virtual_input;
mod ai_v04_visual_diff;
mod ai_v05_governance;
mod app_resizes_itself;
mod background_effect;
mod child_ends;
mod child_env;
mod chrome_redraw;
mod client_disconnect;
mod client_fullscreen;
mod closing_fade;
mod color_management;
mod color_representation;
mod config_errors;
mod dark_screen;
mod desktop_compat;
mod dialog_size;
mod disconnect_log;
mod dmabuf_feedback;
mod dmabuf_release;
mod dmabuf_steady_imports;
mod drag_and_copy;
mod drag_follows_pointer;
mod drag_icon;
mod draw_at_once;
mod dwindle;
mod edge_shot;
mod edge_values;
mod explicit_sync;
mod ext_workspace;
mod fcitx5;
mod first_run;
mod floating_snap;
mod frame_waits;
mod fullscreen_motion;
mod fullscreen_switch;
mod fussy_cases;
mod get_config;
mod global_shortcuts;
mod gone_objects;
mod hdr_on_card;
mod host_relay;
mod i3_in_the_loop;
mod idle_inhibit;
mod input_owners;
mod input_per_device;
mod keep_ready;
mod keeps_drawing;
mod keyboard_focus;
mod keyboard_leds;
mod keyboard_messages;
mod keyboards_and_locks;
mod late_client;
mod layer_closed;
mod layer_popup;
mod light_dark;
mod live_switch;
mod live_switch_gtk;
mod live_switch_hostile;
mod live_switch_lock;
mod live_switch_old_build;
mod live_switch_protocols;
mod live_switch_session;
mod live_switch_settings;
mod live_switch_slow;
mod live_switch_sync;
mod lock_fade;
mod lock_holds;
mod logout;
mod look_choice;
mod look_inside;
mod look_retro;
mod look_shot;
mod loop_rules;
mod menu_keyboard;
mod menu_reactive;
mod monitors_on_card;
mod mouse_bindings;
mod moved_on_top;
mod moving_wallpaper;
mod never_stretch;
mod news;
mod old_versions;
mod on_card;
mod open_settle;
mod output_enter_leave;
mod output_management;
mod output_power;
mod overview;
mod overview_drag;
mod overview_moves;
mod overview_names;
mod overview_put_away;
mod part_styles;
mod pen_messages;
mod per_output_scale;
mod pins;
mod plugs_on_card;
mod pointer_during_drag;
mod pointer_follows_focus;
mod pointer_hides;
mod pointer_on_screens;
mod pointer_rebase;
mod popup_arrival;
mod popup_position;
mod private_windows;
mod resize_lag;
mod resize_no_stretch;
mod resize_times;
mod resize_translucent;
mod runtime_lifecycle;
mod screencopy;
mod screens_told;
mod sdr_targets;
mod seam_drag;
mod selection_after_focus_loss;
mod selection_messages;
mod server_decoration;
mod session_lock;
mod shell_float;
mod shell_messages;
mod stack_zoom;
mod subsurface_order;
mod subsurface_places;
mod suspended;
mod sway_parity;
mod sway_shortcuts;
mod target_size_first;
mod tiled_drag;
mod title_bars;
mod toplevel_drag;
mod touch_and_pen;
mod transaction_settle;
mod tree_ipc;
mod turned_pictures;
mod unknown_values;
mod unmapped_toplevel;
mod v07_m1b_sway_parity_wm_perf;
mod v07_m2a_scene_graph_pointer;
mod vulkan_renderer;
mod vulkan_window_gpu;
mod wayland_core;
mod window_capture;
mod window_row;
mod window_switcher;
mod window_views;
mod workspace_switch;
mod workspace_switch_visible;
mod workspace_switcher;
mod workspace_to_output;
mod x11_clipboard;
mod x11_pointer;
mod xdg_ping;
mod xwayland;

/// Cargo no longer finds the files of this folder by itself: one that is not named above would
/// never run, and nothing would say so.
#[test]
fn every_test_file_is_in_this_program() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests");
    let named = include_str!("main.rs");
    let missing: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            name.strip_suffix(".rs").map(str::to_owned)
        })
        .filter(|module| module != "main")
        .filter(|module| !named.lines().any(|line| line == format!("mod {module};")))
        .collect();
    assert!(
        missing.is_empty(),
        "add `mod <name>;` to tests/main.rs for {missing:?}"
    );
}
