//! Every setting of how windows look: what it takes, what it refuses and with which words, and
//! that TOML and sway's syntax give the same config.

use poise_config::sway::parse_sway_config_with_base;
use poise_config::{LookKind, PoiseConfig};
use poise_types::{Border, Setting};

/// A setting, values that it takes (each end of the range is there), values that it refuses, what
/// the warning says it takes, and what it is without a config.
type Case = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
    &'static str,
    &'static str,
);

const SWITCH: &[&str] = &["on", "off"];
const NO_SWITCH: &[&str] = &["2", "maybe", "on off"];
const COLORS: &[&str] = &["#102030", "#10203040"];
const NO_COLOR: &[&str] = &["red", "#12", "#gggggg"];
const TIMES: &[&str] = &["off", "1", "250", "5000"];
const NO_TIME: &[&str] = &["0.5", "5001", "-1", "fast", "nan"];

const CASES: &[Case] = &[
    (
        "default_border",
        &["pixel 0", "pixel 1.5", "pixel 20"],
        &["pixel 21", "pixel -1"],
        "must be 0 to 20",
        "pixel 2",
    ),
    (
        "default_floating_border",
        &["pixel 0", "pixel 20"],
        &["pixel 20.5"],
        "must be 0 to 20",
        "normal 2",
    ),
    (
        "floating_snap",
        SWITCH,
        NO_SWITCH,
        "must be on or off",
        "on",
    ),
    (
        "hide_lone_tab",
        SWITCH,
        NO_SWITCH,
        "must be on or off",
        "off",
    ),
    (
        "corner_radius",
        &["0", "16", "99"],
        &["-1", "99.5", "200", "round", "nan", "1 2"],
        "must be 0 to 99",
        "16",
    ),
    (
        "smart_corner_radius",
        SWITCH,
        NO_SWITCH,
        "must be on or off",
        "off",
    ),
    ("blur", SWITCH, NO_SWITCH, "must be on or off", "off"),
    ("blur_xray", SWITCH, NO_SWITCH, "must be on or off", "off"),
    (
        "blur_passes",
        &["0", "10"],
        &["11", "-1", "1.5", "x"],
        "must be a whole number from 0 to 10",
        "3",
    ),
    (
        "blur_radius",
        &["0", "10"],
        &["-0.1", "10.1", "x"],
        "must be 0 to 10",
        "5",
    ),
    (
        "blur_noise",
        &["0", "1"],
        &["-0.1", "1.1"],
        "must be 0 to 1",
        "0.02",
    ),
    (
        "blur_brightness",
        &["0", "2"],
        &["-0.1", "2.1"],
        "must be 0 to 2",
        "0.9",
    ),
    (
        "blur_contrast",
        &["0", "2"],
        &["-0.1", "2.1"],
        "must be 0 to 2",
        "0.9",
    ),
    (
        "blur_saturation",
        &["0", "2"],
        &["-0.1", "2.1"],
        "must be 0 to 2",
        "1.1",
    ),
    ("shadows", SWITCH, NO_SWITCH, "must be on or off", "on"),
    (
        "shadow_blur_radius",
        &["0", "99"],
        &["-1", "100"],
        "must be 0 to 99",
        "20",
    ),
    (
        "shadow_offset",
        &["0 0", "-99.9 99.9"],
        &["100 0", "0 -100", "4", "a b", "1 2 3"],
        "must be two numbers from -99.9 to 99.9",
        "0 0",
    ),
    (
        "shadow_color",
        COLORS,
        NO_COLOR,
        "must be a #rrggbb or #rrggbbaa colour",
        "#0000007f",
    ),
    (
        "shadow_inactive_color",
        COLORS,
        NO_COLOR,
        "must be a #rrggbb or #rrggbbaa colour",
        "#0000007f",
    ),
    (
        "default_dim_inactive",
        &["0", "0.25", "1"],
        &["-0.1", "1.1"],
        "must be 0 to 1",
        "0",
    ),
    (
        "dim_inactive_colors.unfocused",
        COLORS,
        NO_COLOR,
        "must be a #rrggbb or #rrggbbaa colour",
        "#000000",
    ),
    (
        "dim_inactive_colors.urgent",
        COLORS,
        NO_COLOR,
        "must be a #rrggbb or #rrggbbaa colour",
        "#900000",
    ),
    (
        "title_align",
        &["left", "center", "right"],
        &["middle"],
        "must be left, center or right",
        "left",
    ),
    (
        "titlebar_padding",
        &["0 0", "16 10"],
        &["wide", "-1", "1 2 3"],
        "must be `<horizontal> [<vertical>]` in whole pixels, 0 to 65535",
        "5 4",
    ),
    (
        "animation_duration_ms",
        &["0", "300", "5000"],
        &["-1", "5001", "fast"],
        "must be 0 to 5000",
        "300",
    ),
    (
        "poise_reduced_motion",
        SWITCH,
        NO_SWITCH,
        "must be on or off",
        "off",
    ),
    (
        "poise_edge lone_ring",
        SWITCH,
        NO_SWITCH,
        "must be on or off",
        "off",
    ),
    (
        "poise_edge next_window",
        &["off", "200", "10000", "always"],
        &["199", "10001", "on", "0"],
        "must be off, always, or 200 to 10000 ms",
        "1400",
    ),
    (
        "poise_edge lines",
        SWITCH,
        NO_SWITCH,
        "must be on or off",
        "on",
    ),
    (
        "poise_edge tone",
        &["auto", "light", "dark"],
        &["grey"],
        "must be auto, light or dark",
        "auto",
    ),
    (
        "poise_edge corner_shape",
        &["circle", "squircle", "10"],
        &["1.9", "10.1", "square"],
        "must be circle, squircle, or 2 to 10",
        "circle",
    ),
    (
        "poise_edge shadows_under",
        &["loose", "all"],
        &["none"],
        "must be loose or all",
        "loose",
    ),
    (
        "poise_edge tabs",
        &["glass", "solid"],
        &["wood"],
        "must be glass or solid",
        "glass",
    ),
    (
        "poise_edge open_scale",
        &["0.5", "1"],
        &["0.4", "1.1"],
        "must be 0.5 to 1",
        "0.96",
    ),
    (
        "poise_edge animation open",
        TIMES,
        NO_TIME,
        "must be off, or 1 to 5000 ms",
        "300",
    ),
    (
        "poise_edge animation close",
        TIMES,
        NO_TIME,
        "must be off, or 1 to 5000 ms",
        "200",
    ),
    (
        "poise_edge animation move",
        TIMES,
        NO_TIME,
        "must be off, or 1 to 5000 ms",
        "the usual spring",
    ),
    (
        "poise_edge animation ring",
        TIMES,
        NO_TIME,
        "must be off, or 1 to 5000 ms",
        "150",
    ),
    (
        "poise_pin_size",
        &["small", "medium", "large"],
        &["huge", "400"],
        "must be small, medium or large",
        "medium",
    ),
    (
        "poise_pin_corner",
        &["top_left", "top_right", "bottom_left", "bottom_right"],
        &["middle", "top left"],
        "must be top_left, top_right, bottom_left or bottom_right",
        "bottom_right",
    ),
];

fn now(config: &PoiseConfig, name: &str) -> String {
    let mut all = config.settings_now();
    all.remove(name).unwrap_or_else(|| panic!("no {name}"))
}

#[test]
fn every_setting_is_in_the_table() {
    let has = |name: &str| CASES.iter().any(|(case, ..)| *case == name);
    for name in Setting::NAMES {
        // The font has a test of its own.
        assert!(has(name) || matches!(name, "poise_edge" | "font"), "{name}");
    }
    for key in Setting::EDGE_KEYS {
        assert!(
            has(&format!("poise_edge {key}")) || key == "animation",
            "{key}"
        );
    }
}

#[test]
fn a_value_that_fits_is_the_value() {
    for (name, good, ..) in CASES {
        for value in *good {
            let parsed = parse_sway_config_with_base(&format!("{name} {value}"), None, None);
            assert_eq!(parsed.warnings, [], "{name} {value}");
            assert_eq!(now(&parsed.config, name), *value, "{name}");
        }
    }
}

#[test]
fn a_value_that_does_not_fit_warns_and_changes_nothing() {
    let empty = parse_sway_config_with_base("", None, None).config;
    for (name, _, bad, expects, keeps) in CASES {
        for value in *bad {
            let src = format!("\n{name} {value}\n");
            let path = std::path::Path::new("/etc/poise/config");
            let mut parsed = parse_sway_config_with_base(&src, None, Some(path));
            let said: Vec<_> = parsed.warnings.iter().map(ToString::to_string).collect();
            let wanted = format!("/etc/poise/config:2: {name} {value}: {expects}, keeping {keeps}");
            assert_eq!(said, [wanted]);
            parsed.config.parse_warnings.clear();
            assert_eq!(parsed.config, empty, "{name} {value}");
        }
    }
}

/// What stays is what an earlier line said, not the default.
#[test]
fn the_warning_says_what_stays() {
    let parsed = parse_sway_config_with_base("corner_radius 8\ncorner_radius 200", None, None);
    let said = parsed.warnings[0].to_string();
    assert_eq!(
        said,
        "line 2: corner_radius 200: must be 0 to 99, keeping 8"
    );
    assert_eq!(parsed.config.appearance.corner_radius, 8.0);
}

#[test]
fn the_block_and_the_lines_are_the_same() {
    let mut block = "poise_edge {\n".to_string();
    let mut lines = String::new();
    for (name, good, ..) in CASES {
        if let Some(key) = name.strip_prefix("poise_edge ") {
            block += &format!("  {key} {}\n", good[good.len() - 1]);
            lines += &format!("{name} {}\n", good[good.len() - 1]);
        }
    }
    block += "}\n";
    let read = |src: &str| {
        let parsed = parse_sway_config_with_base(src, None, None);
        assert_eq!(parsed.warnings, [], "{src}");
        parsed.config
    };
    assert_eq!(read(&block), read(&lines));

    let parsed = parse_sway_config_with_base("poise_edge {\n  glow 3\n}\n", None, None);
    let said = parsed.warnings[0].to_string();
    assert!(
        said.starts_with("line 2: poise_edge glow 3: is not a setting"),
        "{said}"
    );
}

/// One config in both languages.
#[test]
fn toml_and_sway_give_the_same_config() {
    let sway = "default_border pixel 3\ndefault_floating_border pixel 1\ncorner_radius 9\n\
         smart_corner_radius on\nblur on\nblur_passes 2\nshadows off\nshadow_offset 1 -2\n\
         default_dim_inactive 0.3\ndim_inactive_colors.unfocused #ff000080\n\
         animation_duration_ms 200\npoise_reduced_motion on\ngaps inner 6\ngaps outer -2\ngaps top 9\n\
         workspace 3 gaps inner 0\n\
         poise_edge {\nlone_ring on\nnext_window always\nlines off\ntone light\n\
         corner_shape squircle\nshadows_under all\ntabs solid\nopen_scale 0.9\n\
         animation open 100\nanimation close off\nanimation move 400\nanimation ring 50\n}\n";
    let toml = r#"
[layout]
inner_gap = 6.0
outer_gap = -2.0
side_gaps = { top = 9.0 }
[workspace_gaps.3]
inner = 0.0
[appearance]
border_width = 3.0
floating_border_width = 1.0
floating_border = "pixel"
corner_radius = 9.0
smart_corner_radius = true
animation_duration_ms = 200.0
reduced_motion = true
[appearance.blur]
enabled = true
passes = 2
[appearance.shadow]
enabled = false
offset = [1.0, -2.0]
[appearance.dim]
amount = 0.3
unfocused = { r = 1.0, g = 0.0, b = 0.0, a = 0.5019608 }
[appearance.edge]
lone_ring = true
next_window = "always"
lines = false
tone = "light"
corner_shape = "squircle"
shadows_under = "all"
tabs = "solid"
open_scale = 0.9
[appearance.edge.animation]
open = 100
close = "off"
move = 400
ring = 50
"#;
    let sway = parse_sway_config_with_base(sway, None, None);
    assert_eq!(sway.warnings, []);
    let toml = PoiseConfig::from_toml(toml).expect("reads");
    assert_eq!(toml.parse_warnings, Vec::new());
    assert_eq!(toml.layout.inner_gap, sway.config.layout.inner_gap);
    assert_eq!(toml.layout.outer_gap, sway.config.layout.outer_gap);
    assert_eq!(toml.layout.side_gaps, sway.config.layout.side_gaps);
    assert_eq!(toml.workspace_gaps, sway.config.workspace_gaps);
    assert_eq!(toml.settings_now(), sway.config.settings_now());
    let (toml, sway) = (toml.appearance, sway.config.appearance);
    assert_eq!(toml.edge, sway.edge);
    assert_eq!(toml.floating_border, Some(Border::Pixel));
    assert_eq!(toml.floating_border, sway.floating_border);
    assert_eq!(toml.dim, sway.dim);
}

/// The TOML keys from before `[appearance.edge]` still say what they said; the new ones win.
#[test]
fn the_older_toml_keys_still_work() {
    let old = "[appearance]\ncorner_exponent = 4.0\nopen_scale = 0.8\nspring_stiffness = 100.0\n";
    let read = PoiseConfig::from_toml(old).expect("reads").appearance;
    let edge = read.for_look(LookKind::Edge);
    assert_eq!((edge.corner_exponent, edge.open_scale), (4.0, 0.8));
    assert_eq!(edge.motion().spring.expect("moves").stiffness, 100.0);
    let new = format!("{old}[appearance.edge]\ncorner_shape = \"circle\"\nopen_scale = 0.9\n");
    let edge = PoiseConfig::from_toml(&new).expect("reads").appearance;
    let edge = edge.for_look(LookKind::Edge);
    assert_eq!((edge.corner_exponent, edge.open_scale), (2.0, 0.9));
}

#[test]
fn gaps_take_what_sway_takes() {
    for kind in [
        "outer",
        "horizontal",
        "vertical",
        "top",
        "right",
        "bottom",
        "left",
    ] {
        for value in ["-500", "0", "500"] {
            let src = format!("gaps {kind} {value}\nworkspace 2 gaps {kind} {value}");
            assert_eq!(
                parse_sway_config_with_base(&src, None, None).warnings,
                [],
                "{src}"
            );
        }
        for value in ["-501", "501", "wide"] {
            let parsed = parse_sway_config_with_base(&format!("gaps {kind} {value}"), None, None);
            let said = parsed.warnings[0].to_string();
            let wanted = format!("line 1: gaps {kind} {value}: must be -500 to 500");
            assert!(said.starts_with(&wanted), "{said}");
        }
    }
    let parsed = parse_sway_config_with_base("gaps inner -1", None, None);
    let said = parsed.warnings[0].to_string();
    assert_eq!(said, "line 1: gaps inner -1: must be 0 to 500, keeping 4");
    assert_eq!(parsed.config.layout.inner_gap, 4.0);
}

/// `animation_duration_ms` gives opening and closing their time; a line of their own wins, and 0
/// beats all of them.
#[test]
fn one_time_sets_the_others() {
    let motion = |src: &str| {
        let config = parse_sway_config_with_base(src, None, None).config;
        let edge = config.appearance.for_look(LookKind::Edge);
        (edge.animates(), edge.motion())
    };
    let (on, m) = motion("animation_duration_ms 600");
    assert!(on);
    assert_eq!((m.open_ms, m.close_ms, m.ring_ms), (600.0, 400.0, 150.0));
    let (_, m) = motion("poise_edge animation close 50\nanimation_duration_ms 600");
    assert_eq!((m.open_ms, m.close_ms), (600.0, 50.0));
    let (on, _) = motion("animation_duration_ms 0\npoise_edge animation open 500");
    assert!(!on);
    let (on, m) = motion("animation_duration_ms 600\npoise_reduced_motion on");
    assert!(!on && m.open_ms == 600.0, "the times stay");
    let (on, m) = motion("poise_edge animation move off");
    assert!(on && m.spring.is_none());
}
