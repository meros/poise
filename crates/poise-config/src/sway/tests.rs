//! Reading a config in sway's syntax.

use poise_math::Srgba;
use poise_types::{TitleAlign, parse_hex_rgba};
use poise_wm::{
    HideEdgeBorders, SmartBorders, SmartGaps, WindowBlur, WindowShadow, WorkspaceAssignment,
};

use super::*;
use crate::{AccelProfile, FocusFollowsMouse, FocusOnWindowActivation, InputAction, MouseWarping};

#[test]
fn font_directive_sets_title_font_last_one_wins_and_survives_toml() {
    let cfg = parse_sway_config(
        "font pango:monospace 8\nbar {\n  font pango:Bar Font 20\n}\nfont pango:Sans Medium 10\n",
    );
    let font = cfg.appearance.font.clone().expect("font parsed");
    assert_eq!(font.families, vec!["Sans".to_string()]);
    assert_eq!((font.weight, font.size_pt), (500, Some(10.0)));
    assert!(
        cfg.parse_warnings.iter().all(|w| w.directive != "font"),
        "{:?}",
        cfg.parse_warnings
    );
    let mut again = PoiseConfig::from_toml(&cfg.to_toml_string()).expect("round trip");
    // The text names every setting, so all of them count as set.
    again.appearance.explicit = cfg.appearance.explicit;
    assert_eq!(again.appearance, cfg.appearance);
    assert!(PoiseConfig::default().appearance.font.is_none());
}

#[test]
fn window_effects_keep_swayfx_defaults_and_survive_toml() {
    let cfg = parse_sway_config(
        "blur enable\nblur_xray on\nblur_passes 11\nblur_radius x\nblur_noise 0\n\
             shadows enable\nshadow_offset 0 -3\nshadow_inactive_color #11223344",
    );
    let blur = cfg.appearance.blur;
    assert!(blur.enabled && blur.xray);
    assert_eq!((blur.passes, blur.radius, blur.noise), (3, 5.0, 0.0));
    let shadow = cfg.appearance.shadow;
    assert_eq!((shadow.blur_radius, shadow.offset), (20.0, [0.0, -3.0]));
    assert_eq!(shadow.color_for(true), WindowShadow::default().color);
    assert_eq!(
        shadow.color_for(false),
        Srgba::from_u8(0x11, 0x22, 0x33, 0x44)
    );

    let mut again = PoiseConfig::from_toml(&cfg.to_toml_string()).expect("round trip");
    // The text names every setting, so all of them count as set.
    again.appearance.explicit = cfg.appearance.explicit;
    assert_eq!(again.appearance, cfg.appearance);
    assert!(!PoiseConfig::default().appearance.blur.enabled);
    assert!(!parse_sway_config("blur disable").appearance.blur.enabled);
}

#[test]
fn title_bar_settings_are_read_as_sway_reads_them() {
    let src = "\
client.focused #689d6a99 #689d6a59 #ebdbb2 #689d6a #689d6a
client.focused_inactive #ebdbb22e #ebdbb214 #ebdbb2 #a89984 #a89984
client.unfocused #00000000 #00000000 #a89984 #32302f #3c3836
client.urgent #cc241d99 #cc241d59 #ebdbb2
titlebar_padding 16 10
title_align center
";
    let parsed = parse_sway_config_with_base(src, None, None);
    assert_eq!(parsed.warnings, vec![], "every title setting has an effect");
    let titles = parsed
        .config
        .appearance
        .titles
        .expect("a sway config has sway titles");
    let hex = |h| parse_hex_rgba(h).unwrap();
    assert_eq!((titles.padding_h, titles.padding_v), (16.0, 10.0));
    assert_eq!(titles.align, TitleAlign::Center);
    assert_eq!(titles.focused.border, hex("#689d6a99"));
    assert_eq!(titles.focused.background, hex("#689d6a59"));
    assert_eq!(titles.focused.text, hex("#ebdbb2"));
    assert_eq!(titles.focused_inactive.child_border, hex("#a89984"));
    assert_eq!(titles.unfocused.child_border, hex("#3c3836"));
    // Three colours: the indicator is the class's default, the child border the background.
    assert_eq!(titles.urgent.indicator, hex("#900000"));
    assert_eq!(titles.urgent.child_border, hex("#cc241d59"));

    let one = parse_sway_config("titlebar_padding 7")
        .appearance
        .titles
        .unwrap();
    assert_eq!((one.padding_h, one.padding_v), (7.0, 7.0));
    let defaults = parse_sway_config("gaps inner 4").appearance.titles.unwrap();
    assert_eq!(defaults, TitleBars::default());
    assert_eq!((defaults.padding_h, defaults.padding_v), (5.0, 4.0));
    assert!(PoiseConfig::default().appearance.titles.is_none());
}

#[test]
fn seat_xcursor_theme_sets_the_pointer_theme() {
    let parsed = parse_sway_config_with_base(
        "seat \"*\" {\n  xcursor_theme capitaine-cursors 32\n}\n",
        None,
        None,
    );
    assert_eq!(parsed.warnings, vec![]);
    let theme = parsed.config.input.xcursor_theme.expect("a theme");
    assert_eq!((theme.name.as_str(), theme.size), ("capitaine-cursors", 32));
    let theme = parse_sway_config("seat seat0 xcursor_theme Adwaita")
        .input
        .xcursor_theme;
    assert_eq!(theme.map(|t| t.size), Some(24), "sway's default size");
    assert!(
        parse_sway_config("seat * xcursor_theme Adwaita big")
            .input
            .xcursor_theme
            .is_none()
    );
}

#[test]
fn title_bar_settings_sway_refuses_are_warned_and_ignored() {
    let src = "\
titlebar_padding 3 2
titlebar_border_thickness x
titlebar_padding -1
title_align middle
client.urgent #ff0000 #00ff00
client.focused #ff0000 #00ff00 nope
";
    let parsed = parse_sway_config_with_base(src, None, None);
    let titles = parsed.config.appearance.titles.unwrap();
    assert_eq!((titles.padding_h, titles.padding_v), (3.0, 2.0));
    assert_eq!(titles.align, TitleAlign::Left);
    assert_eq!(titles.urgent, TitleBars::default().urgent);
    let warned: Vec<_> = parsed.warnings.iter().map(|w| w.line).collect();
    assert_eq!(warned, vec![2, 3, 4, 5, 6]);
    let roundtrip = PoiseConfig::from_toml(&parsed.config.to_toml_string()).unwrap();
    assert_eq!(roundtrip.appearance.titles, Some(titles));
}

#[test]
fn parses_real_swayfx_posture_config_subset() {
    let sample = r#"
gaps inner 4
gaps outer 0
corner_radius 14
shadows enable
shadow_blur_radius 4
shadow_color #00000033
blur enable
blur_passes 1
blur_radius 5
default_border pixel 1
focus_follows_mouse yes
client.focused #689d6a99 #689d6a59 #ebdbb2 #689d6a #689d6a
client.unfocused #00000000 #00000000 #a89984 #32302f #3c3836
client.focused_inactive #ebdbb22e #ebdbb214 #ebdbb2 #a89984 #a89984
bindsym --no-repeat Mod4+Tab exec posture-jump step
bindsym Mod4+space nop posture toggle
bindsym Mod4+3 workspace number 17:w3
bindsym --locked Mod4+Shift+o exec 'swaymsg "output * power on"'
bindswitch --locked lid:on exec 'swaymsg -q "output * power off"; loginctl lock-session'
input "type:keyboard" {
  xkb_layout se
  xkb_numlock enabled
  repeat_delay 200
  repeat_rate 40
}
input "type:touchpad" {
  accel_profile flat
  natural_scroll enabled
  pointer_accel 0.2
  scroll_factor 0.25
  tap disabled
}
output "*" {
  bg /home/user/Pictures/wallpapers/beach-waves-4k.jpg fill
}
mode "posture-jump" {
  bindsym Escape mode default; exec posture-jump cancel
}
for_window [app_id="pwvucontrol"] floating enable
for_window [title="Picture in picture"] floating enable, sticky enable, border none
for_window [class="steam"] floating enable
for_window [shell="xwayland"] border none
xwayland force
workspace "33:wp" output "eDP-1"
layer_effects "posture-bar" {
  liquid_glass enable;
  liquid_glass_bezel 18;
  liquid_glass_surface droplet;
  liquid_glass_fill_key #32302f;
  liquid_glass_fill_key_alpha 0.500000;
  corner_radius 19;
}
"#;
    let cfg = parse_sway_config(sample);
    assert_eq!(cfg.layout.inner_gap, 4.0);
    assert_eq!(cfg.appearance.corner_radius, 14.0);
    assert_eq!(cfg.appearance.corner_exponent, 2.0, "SwayFX draws arcs");
    let blur = WindowBlur {
        enabled: true,
        passes: 1,
        radius: 5.0,
        ..WindowBlur::default()
    };
    assert_eq!(cfg.appearance.blur, blur);
    assert_eq!(blur.reach(), 20.0);
    let shadow = cfg.appearance.shadow;
    assert!(shadow.enabled);
    assert_eq!(shadow.blur_radius, 4.0);
    assert_eq!(shadow.color_for(false), Srgba::from_u8(0, 0, 0, 0x33));
    let hex = |h| parse_hex_rgba(h).unwrap().to_linear().to_oklab().to_oklch();
    assert_eq!(cfg.appearance.focused_border, hex("#689d6a"));
    assert_eq!(cfg.appearance.border_width, 1.0);
    assert_eq!(cfg.input.xkb_layout, "se");
    assert_eq!(cfg.input.repeat_delay, 200);
    assert_eq!(cfg.input.repeat_rate, 40);
    assert!(cfg.input.touchpad.natural_scroll);
    assert_eq!(cfg.input.touchpad.accel_profile, AccelProfile::Flat);
    assert!(!cfg.input.touchpad.tap);
    assert_eq!(
        cfg.wallpaper.path.as_deref(),
        Some(std::path::Path::new(
            "/home/user/Pictures/wallpapers/beach-waves-4k.jpg"
        ))
    );
    assert_eq!(cfg.window_rules.len(), 4);
    assert_eq!(cfg.window_rules[2].class.as_deref(), Some("steam"));
    assert_eq!(cfg.window_rules[2].floating, Some(true));
    assert_eq!(
        cfg.window_rules[3].shell,
        Some(poise_wm::WindowShell::Xwayland)
    );
    assert_eq!(cfg.xwayland, crate::XwaylandMode::Force);
    assert_eq!(cfg.switch_bindings.len(), 1);
    assert_eq!(
        cfg.workspace_outputs,
        vec![WorkspaceAssignment {
            workspace: "33:wp".into(),
            outputs: vec!["eDP-1".into()],
        }]
    );
    let bar_fx = cfg.layer_effects.get("posture-bar").expect("bar glass");
    assert!(bar_fx.liquid_glass);
    assert_eq!(bar_fx.bezel, 18.0);
    assert_eq!(bar_fx.corner_radius, 19.0);
    assert_eq!(bar_fx.fill_key, "#32302f");

    assert!(cfg.output_config("eDP-1").is_none());

    let keymap = cfg.build_keymap();
    assert!(
        keymap
            .lookup_full(
                "posture-jump",
                Modifiers::NONE,
                "escape",
                true,
                false,
                false
            )
            .is_some()
    );
    assert!(
        keymap
            .lookup_full("default", Modifiers::SUPER, "space", true, false, false)
            .is_some()
    );
    assert!(
        keymap
            .lookup_full("default", Modifiers::SUPER_SHIFT, "o", true, false, true)
            .is_some()
    );
}

#[test]
fn parses_bindcode_flags_and_workspace_assignments() {
    let cfg = parse_sway_config(
        r#"
bindcode --release Mod4+38 exec one
bindsym --to-code --input-device=1:1:kbd Mod5+Mod4+a exec two
bindcode Mod4+a exec not-a-code
bindsym --tap Super_L poise_overview
workspace 3 output DP-1 eDP-1
bindsym Mod4+1 workspace number 1:web
mode "x" {
  bindsym 2 workspace 2
}
"#,
    );
    let [code, sym, tap, _, _] = &cfg.custom_keybindings[..] else {
        panic!("{:?}", cfg.custom_keybindings);
    };
    assert_eq!(code.key, poise_input::keycode_key(38));
    assert!(code.on_release && !code.to_code);
    assert_eq!(sym.key, "a");
    assert!(sym.to_code && sym.modifiers.mod5 && sym.modifiers.super_key);
    assert!(tap.on_tap && !tap.on_release && !sym.on_tap);
    assert_eq!(tap.action, InputAction::ToggleOverview);
    assert_eq!(cfg.workspace_outputs[0].outputs, ["DP-1", "eDP-1"]);
    let bound = cfg.bound_workspaces();
    assert_eq!(bound.len(), 1, "only the default mode names workspaces");
    assert_eq!(bound[0].name, "1:web");
}

#[test]
fn only_a_key_binding_alone_answers_an_agent() {
    let config = parse_sway_config(
        "bindsym Mod4+F9 poise_approve\nbindsym Mod4+F10 poise_reject\n\
             bindsym Mod4+F11 nop; poise_approve\nbindsym Mod4+F12 poise_approve all\n\
             bindgesture swipe:3:up poise_approve\nbindswitch lid:on poise_approve\n",
    );
    let answers: Vec<_> = config
        .custom_keybindings
        .iter()
        .map(|b| (b.key.as_str(), b.action.clone()))
        .collect();
    assert_eq!(
        answers,
        [
            ("f9", InputAction::ApproveRequest),
            ("f10", InputAction::RejectRequest)
        ]
    );
    assert!(config.gesture_bindings.is_empty() && config.switch_bindings.is_empty());
    assert_eq!(
        config.parse_warnings.len(),
        4,
        "{:?}",
        config.parse_warnings
    );
}

#[test]
fn parses_bindgesture_seat_inhibitor_and_inhibited_bindsym() {
    let sample = r#"
bindgesture swipe:3:right workspace prev
bindgesture --exact swipe:4:left+up exec notify-send diag
bindgesture pinch:inward exec overview
bindgesture hold:3 nop
bindgesture swipe:3:sideways workspace next
bindsym --inhibited Mod4+Shift+l exec swaylock
bindsym Mod4+q kill
seat * shortcuts_inhibitor disable
"#;
    let cfg = parse_sway_config(sample);
    assert_eq!(cfg.gesture_bindings.len(), 4, "invalid spec is skipped");
    let g = &cfg.gesture_bindings[0];
    assert_eq!(g.kind, poise_input::GestureKind::Swipe);
    assert_eq!(g.fingers, Some(3));
    assert_eq!(g.directions, vec![poise_input::GestureDirection::Right]);
    assert!(!g.exact);
    assert!(cfg.gesture_bindings[1].exact);
    assert_eq!(cfg.gesture_bindings[2].fingers, None);
    assert!(matches!(
        cfg.gesture_bindings[2].action,
        InputAction::Spawn(ref s) if s == "overview"
    ));
    assert_eq!(
        cfg.input.shortcuts_inhibitor,
        ShortcutsInhibitorPolicy::Disable
    );
    let lock = cfg
        .custom_keybindings
        .iter()
        .find(|b| b.key == "l")
        .unwrap();
    assert!(lock.inhibited);
    let kill = cfg
        .custom_keybindings
        .iter()
        .find(|b| b.key == "q")
        .unwrap();
    assert!(!kill.inhibited);

    let block = parse_sway_config("seat seat0 {\n  shortcuts_inhibitor enable\n}\n");
    assert_eq!(
        block.input.shortcuts_inhibitor,
        ShortcutsInhibitorPolicy::Enable
    );
}

#[test]
fn hdr_try_is_only_a_command() {
    let cfg = parse_sway_config("output eDP-1 {\n  hdr try\n  scale 1.5\n}\n");
    let edp = cfg.output_config("eDP-1").expect("eDP-1");
    assert_eq!((edp.hdr, edp.scale), (None, Some(1.5)));
}

#[test]
fn parses_sway_output_directives_single_line_and_block() {
    let cfg = parse_sway_config(
        r#"
output eDP-1 mode 2880x1800@120Hz scale 1.75 pos 0 0
output "DP-1" {
  mode 3840x2160@60.000Hz
  position 1646 0
  transform 90
  adaptive_sync on
  hdr off
  sdr_brightness 250
  overlays off
  bg /tmp/wall.png fill
}
output HDMI-A-1 disable
output * scale 1
bindswitch --reload --locked lid:on output eDP-1 disable
bindswitch --reload --locked lid:off output eDP-1 enable
"#,
    );
    let edp = cfg.output_config("eDP-1").expect("eDP-1");
    assert_eq!(edp.scale, Some(1.75));
    assert_eq!(edp.position, Some((0, 0)));
    let mode = edp.mode.expect("mode");
    assert_eq!(
        (mode.width, mode.height, mode.refresh_mhz),
        (2880, 1800, Some(120_000))
    );
    let dp = cfg.output_config("DP-1").expect("DP-1");
    assert_eq!(dp.position, Some((1646, 0)));
    assert_eq!(dp.transform, Some(poise_wm::OutputTransform::Rotate270));
    assert_eq!(dp.adaptive_sync, Some(poise_wm::AdaptiveSync::Always));
    assert_eq!((dp.hdr, dp.sdr_brightness), (Some(false), Some(250.0)));
    assert_eq!(
        (edp.hdr, edp.overlays),
        (None, None),
        "unset: the backend decides"
    );
    assert_eq!(dp.overlays, Some(false));
    assert_eq!(dp.scale, Some(1.0));
    assert!(!cfg.output_config("HDMI-A-1").expect("hdmi").is_enabled());
    assert_eq!(
        dp.wallpaper.as_ref().and_then(|w| w.path.as_deref()),
        Some(std::path::Path::new("/tmp/wall.png"))
    );
    assert!(
        cfg.wallpaper.path.is_none(),
        "output-specific bg must not overwrite global wallpaper"
    );
    assert_eq!(cfg.switch_bindings.len(), 2);
    let lid_on = cfg
        .build_keymap()
        .lookup_switch("lid:on", false)
        .into_iter()
        .next()
        .map(|b| b.commands.clone())
        .expect("lid:on binding");
    assert_eq!(
        lid_on,
        vec![poise_wm::WmCommand::OutputConfig {
            target: "eDP-1".into(),
            directives: vec![poise_wm::OutputDirective::Disable],
        }]
    );
}

#[test]
fn parses_arbitrary_for_window_hide_lone_tab_and_glass_tab_strip() {
    let cfg = parse_sway_config(
        r#"
hide_lone_tab on
for_window [app_id="foot" floating] resize set 800 600, move position center, blur disable, shadows disable
for_window [title="^PiP$"] move container to workspace 3, sticky enable, mark pip
layer_effects "tab-strip" {
  liquid_glass enable;
  liquid_glass_surface squircle;
  liquid_glass_fill_key #32302f;
  liquid_glass_fill_key_alpha 0.50;
  corner_radius 14;
}
"#,
    );
    assert!(cfg.appearance.hide_lone_tab);
    let roundtrip = PoiseConfig::from_toml(&cfg.to_toml_string()).expect("toml round trip");
    assert!(roundtrip.appearance.hide_lone_tab);

    assert_eq!(cfg.window_rules.len(), 2);
    let r0 = &cfg.window_rules[0];
    assert_eq!(r0.app_id.as_deref(), Some("foot"));
    assert!(r0.criteria.as_ref().is_some_and(|c| c.floating));
    assert_eq!(
        r0.command.as_deref(),
        Some("resize set 800 600, move position center, blur disable, shadows disable")
    );

    let r1 = &cfg.window_rules[1];
    assert_eq!(r1.title.as_deref(), Some("^PiP$"));
    assert_eq!(r1.sticky, Some(true));
    assert_eq!(
        r1.command.as_deref(),
        Some("move container to workspace 3, sticky enable, mark pip")
    );

    let tab_fx = cfg
        .layer_effects
        .get("tab-strip")
        .expect("tab-strip glass material");
    assert!(tab_fx.liquid_glass);
    assert_eq!(tab_fx.corner_radius, 14.0);
    assert_eq!(tab_fx.fill_key, "#32302f");

    assert!(
        !parse_sway_config("hide_lone_tab off")
            .appearance
            .hide_lone_tab
    );
}

#[test]
fn parses_variables_continuations_assign_and_new_sway_directives() {
    let src = r#"
set $mod Mod1
set $term foot
set $ws1 "1:code"
set $ws10 "10:ops"
set $launch $term --title=main

floating_modifier $mod inverse
floating_minimum_size 120 x 90
floating_maximum_size 1600 x 900
workspace_auto_back_and_forth yes
floating_snap off
settle_hold_ms 80
poise_overview_gesture 3
poise_strip_gesture off
poise_ai_socket on
poise_keep_ready $term -e top
smart_gaps inverse_outer
smart_borders no_gaps
hide_edge_borders smart_no_gaps
default_border pixel 3
default_floating_border pixel 1
mouse_warping container
focus_follows_mouse always
focus_on_window_activation urgent

assign [app_id="^firefox$"] → number 2:web
assign [class="Slack"] -> $ws10

bindsym $mod+Return \
    exec $launch
bindsym $mod+0 workspace $ws10
bindsym $mod+1 workspace $ws1

output * bg /wall/default.png fill
output DP-1 bg /wall/dp1.png stretch

unknown_magic_directive 42
"#;
    let parsed = parse_sway_config_with_base(src, None, None);
    let cfg = &parsed.config;

    assert_eq!(
        cfg.floating_modifier.modifier,
        Some(Modifiers {
            alt: true,
            ..Modifiers::NONE
        })
    );
    assert!(cfg.floating_modifier.inverse);
    let zoom = |lines: &str| PoiseConfig::from_sway_config(lines).zoom_keys();
    let alt_ctrl = Modifiers {
        alt: true,
        ctrl: true,
        ..Modifiers::NONE
    };
    assert_eq!(
        cfg.zoom_keys(),
        Some(alt_ctrl),
        "those of the floating modifier"
    );
    assert_eq!(zoom("poise_zoom_modifier Mod4"), Some(Modifiers::SUPER));
    assert_eq!(zoom("poise_zoom_modifier none"), None);
    assert_eq!(zoom("floating_modifier none"), None);
    assert!(cfg.ai_socket);
    assert_eq!(cfg.keep_ready, ["foot -e top"]);
    assert!(
        !parse_sway_config("gaps inner 4").ai_socket,
        "off by default"
    );
    assert_eq!(cfg.layout.floating_minimum_size, (120, 90));
    assert_eq!(cfg.layout.floating_maximum_size, (1600, 900));
    assert!(cfg.layout.workspace_auto_back_and_forth);
    assert!(!cfg.layout.floating_snap);
    assert!(parse_sway_config("").layout.floating_snap, "on by default");
    assert_eq!(cfg.layout.settle_hold_ms, 80);
    assert_eq!(cfg.overview_swipe_fingers, [3]);
    assert_eq!(cfg.workspace_swipe_fingers, 3);
    assert_eq!(cfg.strip_swipe_fingers, 0);
    let off = parse_sway_config("poise_overview_gesture off");
    assert!(off.overview_swipe_fingers.is_empty() && off.workspace_swipe_fingers == 0);
    assert_eq!(PoiseConfig::default().overview_swipe_fingers, [3, 4]);
    assert_eq!(cfg.layout.smart_gaps, SmartGaps::InverseOuter);
    assert_eq!(cfg.appearance.smart_borders, SmartBorders::NoGaps);
    assert_eq!(
        cfg.appearance.hide_edge_borders,
        HideEdgeBorders::SmartNoGaps
    );
    assert_eq!(cfg.appearance.border_width, 3.0);
    assert_eq!(cfg.appearance.floating_border_width, Some(1.0));
    assert_eq!(cfg.focus_follows_mouse, FocusFollowsMouse::Always);
    assert_eq!(cfg.mouse_warping, MouseWarping::Container);
    assert_eq!(
        parse_sway_config("").mouse_warping,
        MouseWarping::Output,
        "as in sway"
    );
    assert_eq!(
        cfg.focus_on_window_activation,
        FocusOnWindowActivation::Urgent
    );

    // Longest-name-first variable expansion: `$ws10` must not be corrupted by `$ws1`.
    assert_eq!(cfg.window_assigns.len(), 2);
    assert_eq!(cfg.window_assigns[0].workspace, "2:web");
    assert!(cfg.window_assigns[0].by_number);
    assert_eq!(cfg.window_assigns[1].workspace, "10:ops");
    assert!(!cfg.window_assigns[1].by_number);

    let quiet =
        parse_sway_config("set $chat signal\nno_focus [app_id=\"^$chat$\" floating]").no_focus;
    assert_eq!(quiet.len(), 1);
    assert_eq!(quiet[0].app_id.as_deref(), Some("^signal$"));
    assert!(quiet[0].floating);

    // Line continuation + nested `$var` expansion in bindsym.
    assert_eq!(cfg.custom_keybindings.len(), 3);
    assert_eq!(
        cfg.custom_keybindings[0].action,
        InputAction::Spawn("foot --title=main".to_string())
    );
    assert_eq!(
        cfg.custom_keybindings[1].raw_command,
        r#"workspace "10:ops""#
    );
    assert_eq!(
        cfg.custom_keybindings[2].raw_command,
        r#"workspace "1:code""#
    );

    // Per-output bg does NOT overwrite global wildcard wallpaper.
    assert_eq!(
        cfg.wallpaper.path.as_deref(),
        Some(Path::new("/wall/default.png"))
    );
    let shown = |cfg: &PoiseConfig| cfg.engine_config().wallpaper.wallpaper();
    let picture = |path, mode| poise_wm::Wallpaper::from_background(path, mode);
    assert_eq!(shown(cfg), picture("/wall/default.png", "fill"));
    // Without one for all outputs, theirs is better than none.
    let own = PoiseConfig {
        wallpaper: crate::WallpaperConfig::default(),
        ..cfg.clone()
    };
    assert_eq!(shown(&own), picture("/wall/dp1.png", "stretch"));

    // Unknown directive produces structured warning rather than being silently ignored.
    assert!(
        parsed
            .warnings
            .iter()
            .any(|w| w.directive == "unknown_magic_directive"),
        "expected structured warning for unknown directive, got {:?}",
        parsed.warnings
    );
}

#[test]
fn include_globs_share_vars_and_guard_cycles() {
    let dir = std::env::temp_dir().join(format!("poise-sway-inc-{}", std::process::id()));
    let conf_d = dir.join("conf.d");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&conf_d).expect("mkdir");

    std::fs::write(dir.join("config"), "set $gap 8\ninclude conf.d/*.conf\n").unwrap();
    std::fs::write(
        conf_d.join("10-gaps.conf"),
        "gaps inner $gap\nset $corner 12\n",
    )
    .unwrap();
    std::fs::write(
        conf_d.join("20-cycle.conf"),
        "corner_radius $corner\ninclude ../config\n",
    )
    .unwrap();

    let parsed = parse_sway_config_file(&dir.join("config")).expect("parse file");
    assert_eq!(parsed.config.layout.inner_gap, 8.0);
    assert_eq!(parsed.config.appearance.corner_radius, 12.0);
    assert!(
        parsed
            .warnings
            .iter()
            .any(|w| w.directive == "include" && w.message.contains("cyclic")),
        "expected cyclic include warning, got {:?}",
        parsed.warnings
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn toml_accepts_legacy_bool_and_sway_enum_variants() {
    let legacy =
        PoiseConfig::from_toml("focus_follows_mouse = false\nfocus_on_window_activation = true\n")
            .expect("legacy bools");
    assert_eq!(legacy.focus_follows_mouse, FocusFollowsMouse::No);
    assert_eq!(
        legacy.focus_on_window_activation,
        FocusOnWindowActivation::Smart
    );

    let modern = PoiseConfig::from_toml(
        "focus_follows_mouse = \"always\"\nfocus_on_window_activation = \"focus\"\n",
    )
    .expect("enum strings");
    assert_eq!(modern.focus_follows_mouse, FocusFollowsMouse::Always);
    assert_eq!(
        modern.focus_on_window_activation,
        FocusOnWindowActivation::Focus
    );
}
