//! The config as a whole: TOML, defaults, looks and what a reload changes.

use poise_types::{AdaptiveSync, OutputDirective};

use super::*;

#[test]
fn the_edge_look_has_defaults_that_the_config_wins_over() {
    let plain = PoiseConfig::from_toml("").expect("valid toml").appearance;
    assert_eq!(plain.for_look(LookKind::Retro), plain);
    let edge = plain.for_look(LookKind::Edge);
    assert_eq!(
        (edge.border_width, edge.corner_radius, edge.corner_exponent),
        (2.0, 16.0, 2.0)
    );
    assert_eq!((edge.animation_duration_ms, edge.open_scale), (300.0, 0.96));
    assert!(edge.shadow.enabled);

    let own = PoiseConfig::from_toml(
        r#"
            [appearance]
            look = "edge"
            border_width = 1.0
            corner_radius = 14.0
            [appearance.shadow]
            enabled = false
            "#,
    )
    .expect("valid toml")
    .appearance;
    assert_eq!(own.look, LookKind::Edge);
    let edge = own.for_look(own.look);
    assert_eq!((edge.border_width, edge.corner_radius), (1.0, 14.0));
    assert_eq!(edge.open_scale, 0.96);
    assert!(!edge.shadow.enabled);

    // Set by code, as tests do.
    let edge = AppearanceConfig {
        border_width: 0.0,
        ..AppearanceConfig::default()
    }
    .for_look(LookKind::Edge);
    assert_eq!((edge.border_width, edge.corner_radius), (0.0, 16.0));
}

#[test]
fn parses_validates_and_diffs_config() {
    let base = PoiseConfig::default();
    let next = PoiseConfig::from_toml(
        r#"
            terminal = "foot"
            [layout]
            inner_gap = 12.0
            outer_gap = 8.0
            default_layout = "splitv"
            [appearance]
            border_width = 3.0
            corner_radius = 10.0
            spring_stiffness = 380.0
            "#,
    )
    .expect("valid toml");

    let diff = base.diff(&next);
    assert!(diff.layout_changed);
    assert!(diff.appearance_changed);
    assert!(diff.keymap_changed);

    let with_outputs = PoiseConfig::from_toml(
        r#"
            [[outputs]]
            name = "eDP-1"
            scale = 1.5
            direct_scanout = true
            hardware_cursor = true
            [outputs.mode]
            width = 2880
            height = 1800
            refresh_mhz = 120000
            "#,
    )
    .expect("valid output config");
    assert!(base.diff(&with_outputs).outputs_changed);
    let edp = with_outputs.output_config("eDP-1").expect("eDP-1");
    assert!((edp.scale.unwrap() - 1.5).abs() < 1e-6);
    assert_eq!(edp.mode.unwrap().refresh_mhz, Some(120_000));
    assert!(PoiseConfig::from_toml("[[outputs]]\nname = \"eDP-1\"\nscale = 0.1").is_err());
}

#[test]
fn runtime_hdr_settings_win_over_the_config_and_unset_ones_do_not() {
    let mut config = OutputConfig::named("eDP-1");
    assert_eq!((config.hdr, config.sdr_brightness), (None, None));
    config.apply_directive(&OutputDirective::Hdr(false), true);
    config.apply_directive(&OutputDirective::SdrBrightness(Some(250.0)), true);
    let mut runtime = OutputConfig::named("eDP-1");
    let merged = runtime.merged_over(&config);
    assert_eq!(
        (merged.hdr, merged.sdr_brightness),
        (Some(false), Some(250.0))
    );
    runtime.apply_directive(&OutputDirective::Hdr(true), true);
    runtime.apply_directive(&OutputDirective::SdrBrightness(Some(100.0)), true);
    let merged = runtime.merged_over(&config);
    assert_eq!(
        (merged.hdr, merged.sdr_brightness),
        (Some(true), Some(100.0))
    );
    runtime.apply_directive(&OutputDirective::SdrBrightness(None), true);
    assert_eq!(runtime.merged_over(&config).sdr_brightness, Some(250.0));
}

#[test]
fn adaptive_sync_reads_booleans_and_fullscreen() {
    for (toml, want) in [
        ("true", AdaptiveSync::Always),
        ("false", AdaptiveSync::Off),
        ("\"fullscreen\"", AdaptiveSync::Fullscreen),
    ] {
        let line = format!("adaptive_sync = {toml}");
        let text = format!("[[outputs]]\nname = \"eDP-1\"\n{line}");
        let cfg = PoiseConfig::from_toml(&text).expect("valid");
        assert_eq!(
            cfg.output_config("eDP-1").unwrap().adaptive_sync,
            Some(want)
        );
        assert!(toml::to_string(&cfg).unwrap().contains(&line), "{line}");
    }
    let bad = "[[outputs]]\nname = \"eDP-1\"\nadaptive_sync = \"maybe\"";
    assert!(PoiseConfig::from_toml(bad).is_err());
}

#[test]
fn output_wildcard_merges_under_specific_entries() {
    let mut cfg = PoiseConfig::default();
    cfg.output_entry_mut("*").scale = Some(2.0);
    cfg.output_entry_mut("*").adaptive_sync = Some(AdaptiveSync::Always);
    let edp = cfg.output_entry_mut("eDP-1");
    edp.scale = Some(1.5);
    edp.enabled = Some(false);
    let dell = cfg.output_entry_mut("Dell Inc. U2720Q ABC123");
    dell.position = Some((1280, 0));

    let e = cfg.output_config("eDP-1").expect("merged");
    assert_eq!(e.scale, Some(1.5));
    assert_eq!(e.adaptive_sync, Some(AdaptiveSync::Always));
    assert!(!e.is_enabled());

    let d = cfg
        .output_config_for("DP-3", "Dell Inc. U2720Q ABC123")
        .expect("by identifier");
    assert_eq!(d.name, "DP-3");
    assert_eq!(d.position, Some((1280, 0)));
    assert_eq!(d.scale, Some(2.0));
    assert!(PoiseConfig::default().output_config("HDMI-A-1").is_none());
}

/// A config from before 0.9 still loads: the look that is gone means edge, and the keys that
/// only it read are ignored.
#[test]
fn a_config_for_the_look_that_is_gone_still_loads() {
    let old = "[appearance]\nlook = \"fx\"\ntab_bar_height = 28.0\nborder_width = 3.0\n\
                   unfocused_border = { l = 0.4, c = 0.1, h = 20.0, a = 1.0 }\n";
    let cfg = PoiseConfig::from_toml(old).expect("loads");
    assert_eq!(cfg.appearance.look, LookKind::Edge);
    assert_eq!(cfg.appearance.border_width, 3.0);
}
