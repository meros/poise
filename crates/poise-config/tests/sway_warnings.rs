//! Every setting in a sway config that Poise does not apply as written gives one warning.

use std::path::Path;

use poise_config::{
    ConfigWarning,
    sway::{parse_sway_config_file, parse_sway_config_with_base},
};

fn warnings(src: &str) -> Vec<ConfigWarning> {
    parse_sway_config_with_base(src, None, Some(Path::new("/etc/sway/config"))).warnings
}

/// The one warning `src` gives, as printed.
fn only(src: &str) -> String {
    let all = warnings(src);
    assert_eq!(all.len(), 1, "{src}: {all:#?}");
    all[0].to_string()
}

fn assert_silent(src: &str) {
    assert_eq!(warnings(src), [], "{src}");
}

#[test]
fn a_warning_names_file_line_setting_and_effect() {
    let text = only("\ninput type:touch {\n  map_to_region 0 0 1 1\n}\n");
    assert!(
        text.starts_with("/etc/sway/config:3: input type:touch map_to_region: not supported"),
        "{text}"
    );
    assert!(text.contains("whole output"), "{text}");
    let no_file = parse_sway_config_with_base("bogus 1", None, None).warnings;
    assert!(no_file[0].to_string().starts_with("line 1: bogus: "));
}

#[test]
fn a_warning_from_an_included_file_names_that_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config"), "include touch.conf\n").unwrap();
    std::fs::write(
        dir.path().join("touch.conf"),
        "\ninput * tool_mode pen relative\n",
    )
    .unwrap();
    let all = parse_sway_config_file(&dir.path().join("config"))
        .unwrap()
        .warnings;
    assert_eq!(all.len(), 1);
    assert!(all[0].to_string().contains("/touch.conf:2: "), "{}", all[0]);
}

#[test]
fn every_sway_input_setting_without_support_warns_once() {
    for setting in [
        "calibration_matrix 1 0 0 0 1 0",
        "clickfinger_button_map lmr",
        "drag enabled",
        "drag_lock enabled",
        "dwtp enabled",
        "events disabled",
        "left_handed enabled",
        "map_from_region 0x0 1x1",
        "map_to_region 0 0 10 10",
        "rotation_angle 90",
        "scroll_button button2",
        "scroll_button_lock enabled",
        "scroll_method edge",
        "tap_button_map lmr",
        "tool_mode pen relative",
        "xkb_capslock enabled",
        "xkb_file /tmp/a.xkb",
        "xkb_model pc105",
        "xkb_rules evdev",
        "xkb_switch_layout next",
    ] {
        for src in [
            format!("input * {setting}"),
            format!("input 1:2:dev {{\n{setting}\n}}"),
        ] {
            let text = only(&src);
            assert!(text.contains("not supported"), "{text}");
        }
    }
}

#[test]
fn an_unknown_input_setting_is_called_unknown() {
    let text = only("input type:touchpad natural_scrol enabled");
    assert!(text.contains("unknown input setting, ignored"), "{text}");
}

#[test]
fn a_selector_poise_cannot_honour_says_what_it_hits() {
    let mouse = only("input 1133:49291:Logitech_G502 pointer_accel -0.5");
    assert!(mouse.contains("applies to every mouse"), "{mouse}");
    let pad = only("input 2:7:Synaptics_touchpad tap enabled");
    assert!(pad.contains("applies to every touchpad"), "{pad}");
    // `TouchPad` is not recognised, so the setting lands on the mice.
    let caps = only("input 2:7:SynPS/2_Synaptics_TouchPad natural_scroll enabled");
    assert!(caps.contains("applies to every mouse"), "{caps}");
    let kbd = only("input 1:1:AT_keyboard xkb_layout se");
    assert!(kbd.contains("applies to every keyboard"), "{kbd}");
    let crossed = only("input type:pointer middle_emulation enabled");
    assert!(crossed.contains("applies to every touchpad"), "{crossed}");
    let typo = only("input type:mouse natural_scroll enabled");
    assert!(typo.contains("unknown input type"), "{typo}");
    // `*` means mice and touchpads in sway, but reaches only one of them here.
    let all = only("input * natural_scroll enabled");
    assert!(all.contains("mice only"), "{all}");
    let all = only("input * scroll_factor 2");
    assert!(all.contains("touchpads only"), "{all}");
}

#[test]
fn a_value_that_is_not_applied_as_written_warns() {
    for (src, part) in [
        ("input type:keyboard repeat_rate fast", "ignored"),
        ("input type:keyboard repeat_delay 1", "uses 50"),
        ("input type:keyboard {\nxkb_layout\n}", "ignored"),
        ("input type:pointer pointer_accel 3", "uses 1"),
        ("input type:pointer pointer_accel nan", "ignored"),
        ("input type:pointer accel_profile fast", "adaptive"),
        (
            "input type:pointer natural_scroll yes",
            "read as `disabled`",
        ),
        ("input type:touchpad scroll_factor x", "ignored"),
        (
            "input type:touchpad click_method button_areas",
            "clickfinger",
        ),
    ] {
        let text = only(src);
        assert!(text.contains(part), "{text}");
    }
}

#[test]
fn applied_input_settings_are_silent() {
    assert_silent(
        "input type:keyboard {\nxkb_layout se\nxkb_variant nodeadkeys\nxkb_options caps:escape\n\
         xkb_numlock enabled\nrepeat_delay 200\nrepeat_rate 40\n}\n\
         input type:pointer {\naccel_profile adaptive\nnatural_scroll disabled\npointer_accel 0.3\n}\n\
         input type:touchpad {\naccel_profile flat\nclick_method clickfinger\ndwt enabled\n\
         middle_emulation enabled\nnatural_scroll enabled\npointer_accel 0.2\nscroll_factor 0.25\n\
         scroll_method two_finger\ntap disabled\n}\n\
         input * {\nxkb_layout se\nrepeat_rate 40\ntap enabled\ndwt enabled\n}\n",
    );
}

#[test]
fn dropped_output_settings_warn() {
    let text = only("output eDP-1 scale 2 max_render_time 5 pos 0 0");
    assert!(
        text.contains("output eDP-1 max_render_time: not supported"),
        "{text}"
    );
    assert!(only("output * {\npower off\n}").contains("not supported"));
    assert!(only("output * scal 2").contains("unknown output setting"));
    assert!(only("output * scale big").contains("cannot read"));
    assert_silent("output * bg #000000 solid_color\noutput eDP-1 mode 1920x1080@60Hz pos 0 0");
}

#[test]
fn dropped_seat_settings_warn() {
    assert_silent("seat * {\nxcursor_theme capitaine-cursors 32\n}");
    assert!(only("seat * xcursor_theme").contains("xcursor_theme <theme>"));
    assert!(only("seat * hide_cursr 5").contains("unknown seat setting"));
    assert!(only("seat * shortcuts_inhibitor maybe").contains("cannot read"));
    assert_silent("seat * shortcuts_inhibitor disable");
}

#[test]
fn other_dropped_directives_warn() {
    for src in [
        "font pango:",
        "no_focus [app_id=\"a\"]",
        "client.urgent #cc241d #cc241d",
        "titlebar_padding wide",
        "title_align middle",
        "bar {\nposition top\n}",
        "workspace 1 gaps inner 5",
        "layer_effects \"bar\" {\nblur enable;\nblurr enable;\n}",
        "layer_effects bar blurr enable",
    ] {
        only(src);
    }
    // Poise applies sway's font.
    assert_silent("font pango:monospace 8\nfont pango:Sans Medium 10");
    // sway ignores these two as well.
    assert_silent("client.background #ffffff\nclient.placeholder #000000 #000000 #ffffff");
}

#[test]
fn map_to_output_is_applied_for_touchscreens_and_pens() {
    let src = "input type:touch map_to_output eDP-1\n\
               input * map_to_output *\n\
               input 1386:21473:Some_Pen map_to_output \"Some Maker Model 1 0x01\"\n\
               input type:tablet_tool map_to_output DP-1\n\
               input type:tablet_tool map_to_output DP-2\n";
    assert_silent(src);
    let cfg = parse_sway_config_with_base(src, None, None).config;
    let output = |id, ty| cfg.input.output_for_input(id, ty);
    assert_eq!(output("1:2:Panel", "touch"), Some("eDP-1"));
    assert_eq!(output("1:2:Pen", "tablet_tool"), Some("DP-2"));
    assert_eq!(
        output("1386:21473:Some_Pen", "tablet_tool"),
        Some("Some Maker Model 1 0x01")
    );
    assert_eq!(output("1:2:Other", "pointer"), Some("*"));

    let mouse = only("input type:pointer map_to_output eDP-1");
    assert!(mouse.contains("only touchscreens"), "{mouse}");
    let none = only("input type:touch {\nmap_to_output\n}");
    assert!(none.contains("no output given"), "{none}");
}
