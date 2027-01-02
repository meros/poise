//! Every setting in a sway config that Poise does not apply as written gives one warning.

use std::path::Path;

use poise_config::{
    ConfigWarning,
    sway::{parse_sway_config_file, parse_sway_config_with_base},
};
use poise_types::Border;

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
    let text = only("\ninput type:tablet_tool {\n  tool_mode pen relative\n}\n");
    assert!(
        text.starts_with("/etc/sway/config:3: input type:tablet_tool tool_mode: not supported"),
        "{text}"
    );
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
    for setting in ["clickfinger_button_map lmr", "tool_mode pen relative"] {
        for src in [
            format!("input * {setting}"),
            format!("input 1:2:dev {{\n{setting}\n}}"),
        ] {
            let text = only(&src);
            assert!(text.contains("not supported"), "{text}");
        }
    }
    assert!(only("input * xkb_switch_layout next").contains("as a command"));
}

#[test]
fn an_unknown_input_setting_is_called_unknown() {
    let text = only("input type:touchpad natural_scrol enabled");
    assert!(text.contains("unknown input setting, ignored"), "{text}");
}

#[test]
fn a_setting_for_a_type_that_does_not_have_it_warns() {
    let crossed = only("input type:pointer tap enabled");
    assert!(crossed.contains("only touchpads have it"), "{crossed}");
    let typo = only("input type:mouse natural_scroll enabled");
    assert!(typo.contains("unknown input type"), "{typo}");
    let locks = only("input 1:1:Kbd xkb_numlock enabled");
    assert!(locks.contains("share their locks"), "{locks}");
}

#[test]
fn input_settings_are_kept_for_one_device() {
    let src = "input 1133:49291:Logitech_G502 pointer_accel -0.5\n\
               input type:pointer pointer_accel 0.5\n\
               input \"1:1:AT Translated\" xkb_layout se\n\
               input * natural_scroll enabled\n";
    assert_silent(src);
    let input = parse_sway_config_with_base(src, None, None).config.input;
    let accel = |id| input.for_device(id, "pointer").pointer_accel;
    assert_eq!(accel("1133:49291:Logitech_G502"), Some(-0.5));
    assert_eq!(accel("1:2:Other"), Some(0.5));
    assert_eq!(input.xkb_layout, "us", "for the other keyboards");
    assert!(input.pointer.natural_scroll && input.touchpad.natural_scroll);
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
            "input type:pointer natural_scroll maybe",
            "expected enabled|disabled",
        ),
        ("input type:touchpad scroll_factor x", "ignored"),
        (
            "input type:touchpad click_method fingers",
            "none|button_areas|clickfinger",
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
    assert_silent("seat * {\nhide_cursor when-typing enable\nhide_cursor 3000\n}");
    assert!(only("seat * hide_cursor soon").contains("ignored"));
}

#[test]
fn other_dropped_directives_warn() {
    for src in [
        "font pango:",
        "no_focus",
        "no_focus [instance=\"a\"]",
        "popup_during_fullscreen smart",
        "client.urgent #cc241d #cc241d",
        "titlebar_padding wide",
        "title_align middle",
        "bar {\nposition top\n}",
        "workspace 1 gaps inner wide",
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
    let output = |id, ty| cfg.input.places_of(id, ty).map_to_output;
    let some = |name: &str| Some(name.to_string());
    assert_eq!(output("1:2:Panel", "touch"), some("eDP-1"));
    assert_eq!(output("1:2:Pen", "tablet_tool"), some("DP-2"));
    assert_eq!(
        output("1386:21473:Some_Pen", "tablet_tool"),
        some("Some Maker Model 1 0x01")
    );
    assert_eq!(output("1:2:Other", "touchpad"), some("*"));

    let mouse = only("input type:pointer map_to_output eDP-1");
    assert!(mouse.contains("only touchscreens"), "{mouse}");
    let none = only("input type:touch {\nmap_to_output\n}");
    assert!(none.contains("no output given"), "{none}");
}

/// What sway configs commonly hold and Poise does not do: read without an error, one line in the
/// log for each kind however often it is there, and every other line keeps its effect.
#[test]
fn a_setting_without_effect_warns_once_and_the_rest_of_the_config_is_used() {
    let src = r#"
default_border normal 3
default_floating_border csd 1
hide_edge_borders vertical
hide_edge_borders both
bindsym Mod4+a border pixel 5
bindsym Mod4+b border pixel 1, border toggle
bindsym --whole-window Mod4+button4 workspace next
bindcode 273 kill
bindsym --input-device=1:2:x Mod4+c kill
bindgesture --input-device=1:2:x swipe:3:left workspace next
bindswitch lid:on opacity 0.5
mode "m" {
    bindsym x border pixel 9
    bindsym y opacity 0.1
}
for_window [class="A"] title_format "<b>[X]</b> %title", border normal
for_window [instance="b"] floating enable
assign [instance="c"] 4
output DP-1 bg /a.png fit #000000
output DP-2 bg /b.png fit #000000
bindsym Mod4+z kill
titlebar_border_thickness 1
gaps inner 7
"#;
    let parsed = parse_sway_config_with_base(src, None, None);
    let mut lines: Vec<_> = parsed
        .warnings
        .iter()
        .map(|w| (w.line, w.directive.as_str()))
        .collect();
    lines.sort_unstable();
    assert_eq!(
        lines,
        [
            (2, "default_border normal"),
            (3, "border csd"),
            (4, "hide_edge_borders vertical|horizontal|both"),
            (10, "--input-device"),
            (17, "markup in title_format"),
            (18, "[instance] and [id]"),
            (20, "fallback colour of output bg"),
            (23, "titlebar_border_thickness"),
        ]
    );
    for w in &parsed.warnings {
        assert!(w.message.starts_with("has no effect in Poise: "), "{w}");
    }

    let cfg = &parsed.config;
    assert_eq!(cfg.appearance.border_width, 3.0);
    assert_eq!(cfg.appearance.floating_border_width, Some(1.0));
    assert_eq!(cfg.appearance.floating_border, Some(Border::Normal));
    assert_eq!(cfg.layout.inner_gap, 7.0);
    assert_eq!(cfg.window_rules.len(), 2);
    assert_eq!(cfg.window_rules[0].border_none, Some(false));
    let format = cfg.window_rules[0].title_format.as_deref();
    assert_eq!(format, Some("[X] %title"));
    assert_eq!(cfg.window_assigns.len(), 1);
    assert_eq!(cfg.custom_keybindings.len(), 6);
    assert_eq!(cfg.mouse_bindings.len(), 2);
    assert_eq!(cfg.gesture_bindings.len(), 1);
    assert_eq!(cfg.switch_bindings.len(), 1);
}

#[test]
fn a_setting_that_asks_for_what_poise_does_is_silent() {
    for word in ["output", "container", "none"] {
        assert_silent(&format!("mouse_warping {word}"));
    }
    assert_silent("hide_edge_borders none");
    assert_silent("hide_edge_borders smart");
    assert_silent("hide_edge_borders --i3 none\nhide_lone_tab on");
    assert_silent("default_border pixel 2");
    assert_silent("default_floating_border normal 2");
    assert_silent("bindsym Mod4+b border normal");
    assert_silent("bindsym Mod4+b border none");
    assert_silent("for_window [app_id=\"x\"] title_format \"🎵 Spotify\"");
    assert_silent("for_window [title=\".\"] title_format \"%app_id: %title\"");
    assert_silent("output * bg /a.png fill");
}

#[test]
fn the_i3_flag_of_hide_edge_borders_points_to_hide_lone_tab() {
    let text = only("hide_edge_borders --i3 none");
    assert!(text.contains("hide_lone_tab on"), "{text}");
}

#[test]
fn what_cannot_be_read_warns_in_a_mode_and_in_blur_too() {
    let text = only("mode \"m\" {\n  bindsym x no_such_command\n}\n");
    assert!(
        text.contains("in mode 'm': unknown") && text.contains("`no_such_command`"),
        "{text}"
    );
    assert!(only("blur_sparkle 3").contains("no setting has the name"));
}

#[test]
fn a_mode_with_pango_markup_has_its_own_name_and_its_bindings() {
    let src = "mode --pango_markup \"<b>resize</b>\" {\n  bindsym x kill\n}\n\
               bindsym Mod4+r mode --pango_markup \"<b>resize</b>\"\n";
    let parsed = parse_sway_config_with_base(src, None, None);
    assert_eq!(parsed.warnings, []);
    let bindings = &parsed.config.custom_keybindings;
    assert_eq!(bindings[0].mode, "<b>resize</b>");
    assert_eq!(
        bindings[1].action,
        poise_config::InputAction::Wm(poise_wm::WmCommand::SetBindingMode(
            "<b>resize</b>".to_string()
        ))
    );
}

fn errors(src: &str) -> Vec<String> {
    let all = warnings(src).into_iter().filter(|w| w.error);
    all.map(|w| w.to_string()).collect()
}

/// An error is a mistake: it shows on the screen, and a reload with one changes nothing.
#[test]
fn a_mistake_is_an_error_and_says_what_is_wrong() {
    for (src, part) in [
        ("bogus 1", "no setting has the name 'bogus'"),
        ("focus left", "a command and not a setting"),
        ("gaps inner wide", "gaps inner wide"),
        ("corner_radius 200", "must be 0 to 99, keeping 16"),
        ("bindsym Mod4+x no_such_command", "`no_such_command`"),
        (
            "bindsym Mod4+nokey kill",
            "no key and no modifier has the name `nokey`",
        ),
        ("bindsym Mdo4+x kill", "has the name `Mdo4`"),
        ("bindsym Mod4+Shift kill", "has no key besides modifiers"),
        ("bindsym Mod4+x", "expected `[flags] <keys> <command>`"),
        (
            "bindswitch door:open kill",
            "expected `[--locked] <lid|tablet>",
        ),
        ("bindgesture wave:3 kill", "no such gesture: `wave:3`"),
        ("for_window [app_id=\"x\"] flaot", "`flaot`"),
        ("exec", "expected a command"),
        ("output X scale big", "cannot read `scale big`"),
        ("output X scal 2", "unknown output setting"),
        ("seat * hide_cursr 5", "unknown seat setting"),
        ("input type:touchpad tap maybe", "expected enabled|disabled"),
        ("input type:pointer pointer_accel fast", "expected a number"),
        ("poise_config_error maybe", "expected on|off"),
        ("mode \"m\" {\nbindsym x kill", "the block has no `}`"),
        ("}", "no block is open"),
    ] {
        let errors = errors(src);
        assert_eq!(errors.len(), 1, "{src}: {errors:#?}");
        assert!(errors[0].contains(part), "{src}: {errors:?}");
    }
}

/// A line that is right for sway never shows on the screen, and a reload goes on.
#[test]
fn a_line_that_sway_takes_is_no_error() {
    for src in [
        "bar {\n  position top\n  colors {\n    background #000000\n  }\n}\ngaps inner 3",
        "no_focus [app_id=\"a\"]",
        "tiling_drag disable",
        "show_marks yes",
        "allow_tearing yes",
        "default_border normal 3",
        "workspace 3",
        "bindsym Mod4+x allow_tearing yes\nunbindsym Mod4+x",
        "unbindsym Mod4+a+b",
        "for_window [app_id=\"a\"] inhibit_idle fullscreen",
        "bindsym Mod4+a+b kill",
        "output * max_render_time 5",
        "output X subpixel rgb",
        "seat * idle_inhibit keyboard",
        "seat * keyboard_grouping none",
        "input type:touch tool_mode pen relative",
        "input type:touchpad clickfinger_button_map lmr",
        "input type:keyboard tap enabled",
        "include /not/there.conf",
        "mode \"m\"\n{\nbindsym x kill\n}",
    ] {
        assert_eq!(errors(src), [""; 0], "{src}");
    }
}

/// Sway's words for on and off. They were read as off.
#[test]
fn the_switches_of_input_take_sways_words() {
    for word in ["yes", "on", "true", "1", "enabled", "active"] {
        let src = format!("input type:touchpad tap {word}");
        let parsed = parse_sway_config_with_base(&src, None, None);
        assert_eq!(parsed.warnings, [], "{src}");
        assert!(parsed.config.input.touchpad.tap, "{src}");
    }
}

/// The setting before it stays, and the line is named.
#[test]
fn a_value_that_cannot_be_read_warns_and_changes_nothing() {
    let src = "workspace_layout tabbed\nworkspace_layout tabs\n\
               hide_lone_tab on\nhide_lone_tab maybe\n\
               animation_duration_ms 120\nanimation_duration_ms fast\n";
    let parsed = parse_sway_config_with_base(src, None, None);
    let lines: Vec<_> = parsed.warnings.iter().map(|w| w.line).collect();
    assert_eq!(lines, [2, 4, 6]);
    let cfg = &parsed.config;
    assert_eq!(cfg.layout.default_layout, poise_wm::LayoutMode::Tabbed);
    assert!(cfg.appearance.hide_lone_tab);
    assert_eq!(cfg.appearance.animation_duration_ms, 120.0);
    assert_silent("workspace_layout default");
}

#[test]
fn an_include_that_names_no_file_warns_and_an_empty_pattern_does_not() {
    assert!(only("include /no/such/poise.conf").contains("no such file: /no/such/poise.conf"));
    assert_silent("include /no/such/config.d/*");
}

#[test]
fn layer_effects_and_a_turn_that_are_dropped_warn() {
    let text = only("layer_effects \"bar\" {\n  shadows enable;\n  blur_xray disable;\n}\n");
    assert!(text.contains("layer_effects shadows"), "{text}");
    assert!(only("output X transform 90 clockwise").contains("not added to the current one"));
}

#[test]
fn private_windows_and_panels() {
    let src = "for_window [app_id=chat] poise_private on\n\
               poise_private_layer bar off\npoise_private_layer toasts on\n\
               poise_private_layer old on\npoise_private_layer old auto\n";
    assert_silent(src);
    let config = parse_sway_config_with_base(src, None, None).config;
    let layers: Vec<_> = config.private_layers.into_iter().collect();
    assert_eq!(layers, [("bar".into(), false), ("toasts".into(), true)]);
    let text = only("poise_private_layer bar maybe");
    assert!(text.contains("expected <namespace> on|off|auto"), "{text}");
}

/// A swipe that `poise_follow` cannot follow, and two lines for one swipe: an error that says what
/// to write, or where the other line is.
#[test]
fn a_gesture_that_cannot_be_is_an_error() {
    const FOLLOW: &str = "bindgesture swipe:3:horizontal poise_follow workspace";
    for (src, part) in [
        (
            "bindgesture swipe:3:vertical poise_follow workspace",
            "write `bindgesture swipe:3:horizontal poise_follow workspace`",
        ),
        (
            "bindgesture swipe:3:left poise_follow workspace",
            "goes both ways",
        ),
        (
            "bindgesture swipe:3:horizontal focus left",
            "a command runs on `left` or `right`",
        ),
        (
            "bindgesture swipe:3:vertical poise_follow fullscreen",
            "expected `workspace`",
        ),
        (
            "bindgesture swipe:3:vertical poise_follow",
            "needs what follows",
        ),
        (
            "bindgesture swipe:horizontal poise_follow strip",
            "no such gesture",
        ),
        (
            "bindgesture pinch:3:vertical poise_follow overview",
            "no such gesture",
        ),
        ("unbindgesture swipe:3:left", "no line before this one"),
        (
            &format!("{FOLLOW}\nbindgesture swipe:3:left focus left"),
            "line 1 binds this gesture too: only this line, `swipe:3:left`, counts",
        ),
        (
            &format!("bindgesture swipe:3:left focus left\n{FOLLOW}"),
            "line 1 binds this gesture too: only this line, `swipe:3:horizontal`, counts",
        ),
        (&format!("{FOLLOW}\n{FOLLOW}"), "line 1 binds this gesture"),
    ] {
        let errors = errors(src);
        assert_eq!(errors.len(), 1, "{src}: {errors:#?}");
        assert!(errors[0].contains(part), "{src}: {errors:?}");
    }
}

/// Sway takes two of its own lines for one gesture, and the later one counts.
#[test]
fn two_lines_of_sways_for_one_gesture_are_a_warning() {
    let two = "bindgesture swipe:3:left focus left\nbindgesture swipe:3:left focus right";
    assert_eq!(errors(two), [""; 0]);
    assert!(only(two).contains("line 1 binds this gesture too"));
    let quiet = two.replace("\nbindgesture", "\nbindgesture --no-warn");
    assert_silent(&quiet);
    let bindings = parse_sway_config_with_base(&quiet, None, None)
        .config
        .gesture_bindings;
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].raw_command, "focus right");
    assert_silent(
        "bindgesture swipe:3:up focus parent\nbindgesture swipe:3:horizontal poise_follow strip workspace\n\
         bindgesture swipe:3 nop",
    );
}

#[test]
fn a_binding_to_a_mouse_button_says_which_and_where() {
    use poise_config::MouseRegion;
    use poise_config::bindings::{SCROLL_RIGHT, SCROLL_UP};
    let bound = |line: &str| {
        let parsed = parse_sway_config_with_base(line, None, None);
        assert_eq!(parsed.warnings, [], "{line}");
        assert!(parsed.config.custom_keybindings.is_empty(), "{line}");
        let [b] = &parsed.config.mouse_bindings[..] else {
            panic!("{line}: {:?}", parsed.config.mouse_bindings);
        };
        b.clone()
    };
    for (name, button) in [
        ("button1", 0x110),
        ("button2", 0x112),
        ("button3", 0x111),
        ("button4", SCROLL_UP),
        ("Button7", SCROLL_RIGHT),
        ("button8", 0x113),
        ("button9", 0x114),
        ("BTN_RIGHT", 0x111),
        ("BTN_FORWARD", 0x115),
    ] {
        assert_eq!(bound(&format!("bindsym {name} kill")).button, button);
    }
    let by_code = bound("bindcode --release Mod4+273 kill");
    assert_eq!((by_code.button, by_code.on_release), (0x111, true));
    assert!(by_code.modifiers.super_key);

    let on = |flags: &str| {
        let MouseRegion {
            title,
            border,
            contents,
        } = bound(&format!("bindsym {flags} button2 kill")).on;
        (title, border, contents)
    };
    assert_eq!(on(""), (true, false, false));
    assert_eq!(on("--border"), (true, true, false));
    assert_eq!(on("--whole-window"), (true, true, true));
    assert_eq!(on("--exclude-titlebar --whole-window"), (false, true, true));
    assert_eq!(on("--border --exclude-titlebar"), (false, true, false));
}

#[test]
fn a_mouse_binding_that_can_not_be_is_an_error() {
    for (line, says) in [
        ("bindsym button10 kill", "no mouse button"),
        ("bindsym BTN_NOWHERE kill", "no mouse button"),
        ("bindsym --tap button2 kill", "is for keys"),
        ("bindsym --whole-window button2 poise_approve", "only a key"),
    ] {
        let all = errors(line);
        assert!(all.len() == 1 && all[0].contains(says), "{line}: {all:?}");
    }
    assert!(only("bindsym button1+button2 kill").contains("more than one key"));
}
