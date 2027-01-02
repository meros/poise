//! Which mode, scale and place each screen gets.

use poise_shell::config::OutputModeConfig;
use poise_types::AdaptiveSync;

use super::*;

fn mode(w: u32, h: u32, r: u32, preferred: bool) -> OutputModeInfo {
    OutputModeInfo {
        width: w,
        height: h,
        refresh_mhz: r,
        preferred,
    }
}

#[test]
fn a_brightness_key_alone_is_work_for_the_backend() {
    let mut mgmt = OutputManagement::default();
    assert!(!mgmt.has_work());
    mgmt.backlight_changed = true;
    assert!(mgmt.has_work());
}

fn head(name: &str, order: u64, modes: Vec<OutputModeInfo>, auto_scale: f64) -> HeadInfo {
    HeadInfo {
        name: name.into(),
        make: "Make".into(),
        model: name.into(),
        serial: String::new(),
        physical_mm: (300, 200),
        modes,
        current_mode: None,
        enabled: false,
        position: (0, 0),
        transform: OutputTransform::Normal,
        scale: 1.0,
        adaptive_sync: AdaptiveSync::Off,
        vrr_active: false,
        auto_scale,
        output_id: None,
        caps: HeadCaps {
            custom_modes: false,
            mode_changes: true,
            transforms: HeadCaps::NORMAL_ONLY | (1 << 1),
            adaptive_sync: false,
            gamma_size: 256,
            kms_hdr: false,
        },
        order,
        refused: Vec::new(),
        link_failed: false,
        choose_mode: false,
    }
}

fn heads() -> BTreeMap<String, HeadInfo> {
    let mut m = BTreeMap::new();
    m.insert(
        "eDP-1".into(),
        head(
            "eDP-1",
            0,
            vec![
                mode(2880, 1800, 120_000, true),
                mode(1920, 1200, 60_000, false),
            ],
            2.0,
        ),
    );
    m.insert(
        "DP-1".into(),
        head(
            "DP-1",
            1,
            vec![
                mode(2560, 1440, 59_951, true),
                mode(2560, 1440, 143_912, false),
            ],
            1.0,
        ),
    );
    m
}

#[test]
fn defaults_enable_preferred_modes_and_tile_left_to_right() {
    let plan = resolve_plan(
        &EngineConfig::default(),
        &BTreeMap::new(),
        &heads(),
        true,
        None,
    )
    .unwrap();
    assert_eq!(plan.len(), 2);
    assert_eq!(plan[0].name, "eDP-1");
    assert_eq!(plan[0].mode, mode(2880, 1800, 120_000, true));
    assert_eq!(plan[0].scale, 2.0);
    assert_eq!(plan[0].position, (0, 0));
    assert_eq!(plan[1].position, (1440, 0));
}

#[test]
fn config_and_overrides_layer_and_explicit_positions_stick() {
    let mut cfg = EngineConfig::default();
    let dp = cfg.output_entry_mut("DP-1");
    dp.mode = Some(OutputModeConfig {
        width: 2560,
        height: 1440,
        refresh_mhz: Some(144_000),
    });
    dp.position = Some((0, 0));
    let mut overrides = BTreeMap::new();
    let mut o = OutputConfig::named("eDP-1");
    o.scale = Some(1.5);
    o.transform = Some(OutputTransform::Rotate90);
    overrides.insert("eDP-1".to_string(), o);

    let plan = resolve_plan(&cfg, &overrides, &heads(), true, None).unwrap();
    let dp = plan.iter().find(|p| p.name == "DP-1").unwrap();
    assert_eq!(dp.mode.refresh_mhz, 143_912);
    assert_eq!(dp.position, (0, 0));
    let edp = plan.iter().find(|p| p.name == "eDP-1").unwrap();
    // Rotated 2880x1800 at 1.5 -> 1200x1920 logical, placed right of DP-1 (2560 wide).
    assert_eq!(edp.position, (2560, 0));
    assert_eq!(edp.transform, OutputTransform::Rotate90);
}

#[test]
fn after_a_crash_hdr_is_off_until_it_is_asked_for() {
    let on = |name: &str| OutputConfig {
        hdr: Some(true),
        scale: Some(1.5),
        ..OutputConfig::named(name)
    };
    let hdr = |cfg: &EngineConfig, ov: &BTreeMap<_, _>| {
        let plan = resolve_plan(cfg, ov, &heads(), false, None).unwrap();
        let p = plan.iter().find(|p| p.name == "DP-1").unwrap();
        (p.hdr, p.scale)
    };
    let by_config = EngineConfig {
        outputs: vec![on("DP-1")],
        ..EngineConfig::default()
    };
    let by_command = BTreeMap::from([("DP-1".to_owned(), on("DP-1"))]);
    for (cfg, mut ov) in [
        (by_config, BTreeMap::new()),
        (EngineConfig::default(), by_command.clone()),
    ] {
        assert_eq!(hdr(&cfg, &ov), (Some(true), 1.5));
        assert!(hold_hdr_off(&cfg, &mut ov));
        assert_eq!(hdr(&cfg, &ov), (Some(false), 1.5), "only HDR is dropped");
        assert!(holds_hdr_off(&ov));
        ov.extend(by_command.clone());
        assert!(!holds_hdr_off(&ov));
        assert_eq!(hdr(&cfg, &ov), (Some(true), 1.5), "asked for again");
    }
    let mut nothing = BTreeMap::new();
    assert_eq!(
        hold_hdr_off(&EngineConfig::default(), &mut nothing),
        HDR_BY_DEFAULT
    );
    assert_eq!(nothing.is_empty(), !HDR_BY_DEFAULT);
}

#[test]
fn the_log_says_what_changes_on_a_lit_head() {
    let mut heads = heads();
    let plan = resolve_plan(
        &EngineConfig::default(),
        &BTreeMap::new(),
        &heads,
        true,
        None,
    )
    .unwrap();
    let mut plan = plan[0].clone();
    // Turning a head on has its own line.
    assert_eq!(plan.change_for(&heads["eDP-1"]), None);

    let head = heads.get_mut("eDP-1").unwrap();
    head.enabled = true;
    head.current_mode = Some(plan.mode);
    head.scale = plan.scale;
    assert_eq!(plan.change_for(head), None);

    plan.mode = mode(2880, 1800, 60_000, false);
    assert_eq!(
        plan.change_for(head).as_deref(),
        Some(
            "eDP-1: 2880x1800@120.000Hz pos 0,0 scale 2.000 transform normal vrr off -> \
                 2880x1800@60.000Hz pos 0,0 scale 2.000 transform normal vrr off"
        )
    );
}

/// A card that lights one screen of two.
#[test]
fn what_does_not_fit_stays_dark_and_takes_no_place() {
    let on = |heads: &BTreeMap<_, _>, most| {
        let config = EngineConfig::default();
        let plan = resolve_plan(&config, &BTreeMap::new(), heads, true, most).unwrap();
        let lit = plan.iter().filter(|p| p.enabled);
        let lit: Vec<_> = lit.map(|p| (p.name.clone(), p.position.0)).collect();
        let left_out = plan.iter().filter(|p| p.left_out).count();
        (lit, left_out)
    };
    let mut heads = heads();
    let (first, second) = ("eDP-1".to_owned(), "DP-1".to_owned());
    assert_eq!(on(&heads, Some(1)), (vec![(first.clone(), 0)], 1));
    assert_eq!(on(&heads, Some(2)).1, 0);
    assert_eq!(on(&heads, None).1, 0);
    // The one that is lit keeps its screen.
    heads.get_mut(&second).expect("a head").enabled = true;
    assert_eq!(on(&heads, Some(1)), (vec![(second, 0)], 1));
}

#[test]
fn strict_requests_reject_unsupported_and_all_disabled() {
    let mut overrides = BTreeMap::new();
    let mut o = OutputConfig::named("DP-1");
    o.mode = Some(OutputModeConfig {
        width: 640,
        height: 480,
        refresh_mhz: None,
    });
    overrides.insert("DP-1".to_string(), o);
    let err = resolve_plan(&EngineConfig::default(), &overrides, &heads(), true, None).unwrap_err();
    assert!(err.contains("not supported"), "{err}");
    // Lenient: DP-1 keeps its preferred mode.
    let plan = resolve_plan(&EngineConfig::default(), &overrides, &heads(), false, None).unwrap();
    assert_eq!(plan[1].mode.width, 2560);

    let mut off = BTreeMap::new();
    for n in ["eDP-1", "DP-1"] {
        let mut c = OutputConfig::named(n);
        c.enabled = Some(false);
        off.insert(n.to_string(), c);
    }
    assert!(resolve_plan(&EngineConfig::default(), &off, &heads(), true, None).is_err());
    let plan = resolve_plan(&EngineConfig::default(), &off, &heads(), false, None).unwrap();
    assert!(plan[0].enabled && !plan[1].enabled);

    let mut flip = BTreeMap::new();
    let mut c = OutputConfig::named("DP-1");
    c.transform = Some(OutputTransform::Flipped);
    flip.insert("DP-1".to_string(), c);
    assert!(resolve_plan(&EngineConfig::default(), &flip, &heads(), true, None).is_err());
}

#[test]
fn adaptive_sync_defaults_to_fullscreen_only_where_supported() {
    let mut heads = heads();
    heads.get_mut("eDP-1").unwrap().caps.adaptive_sync = true;
    let sync = |cfg: &EngineConfig, ov: &BTreeMap<_, _>, heads: &BTreeMap<_, _>, strict| {
        let plan = resolve_plan(cfg, ov, heads, strict, None)?;
        let of = |n: &str| plan.iter().find(|p| p.name == n).unwrap().adaptive_sync;
        Ok::<_, String>((of("eDP-1"), of("DP-1")))
    };
    let none = BTreeMap::new();
    let mut cfg = EngineConfig::default();
    for strict in [true, false] {
        assert_eq!(
            sync(&cfg, &none, &heads, strict),
            Ok((AdaptiveSync::Fullscreen, AdaptiveSync::Off))
        );
    }

    // `off` at runtime holds, and a reload (no overrides) returns to the default.
    let ask = |name: &str, when| {
        let mut c = OutputConfig::named(name);
        c.adaptive_sync = Some(when);
        BTreeMap::from([(name.to_string(), c)])
    };
    let off = ask("eDP-1", AdaptiveSync::Off);
    assert_eq!(
        sync(&cfg, &off, &heads, true),
        Ok((AdaptiveSync::Off, AdaptiveSync::Off))
    );
    heads.get_mut("eDP-1").unwrap().enabled = true;
    assert_eq!(
        sync(&cfg, &none, &heads, false),
        Ok((AdaptiveSync::Fullscreen, AdaptiveSync::Off))
    );

    // Asking for it on a head without it is an error; `output *` in the config is not, and
    // leaves that head's other settings alone.
    let on = ask("DP-1", AdaptiveSync::Always);
    assert!(sync(&cfg, &on, &heads, true).is_err());
    let all = cfg.output_entry_mut("*");
    all.adaptive_sync = Some(AdaptiveSync::Always);
    all.scale = Some(1.5);
    for strict in [true, false] {
        assert_eq!(
            sync(&cfg, &none, &heads, strict),
            Ok((AdaptiveSync::Always, AdaptiveSync::Off))
        );
        let plan = resolve_plan(&cfg, &none, &heads, strict, None).unwrap();
        assert!(plan.iter().all(|p| p.scale == 1.5));
    }
}

#[test]
fn a_layout_sent_back_keeps_the_adaptive_sync_rule() {
    let mut h = heads().remove("eDP-1").unwrap();
    h.enabled = true;
    h.adaptive_sync = AdaptiveSync::Fullscreen;
    assert_eq!(h.adaptive_sync_asked(true), AdaptiveSync::Fullscreen);
    assert_eq!(h.adaptive_sync_asked(false), AdaptiveSync::Off);
    h.adaptive_sync = AdaptiveSync::Off;
    assert_eq!(h.adaptive_sync_asked(true), AdaptiveSync::Always);
}

#[test]
fn lid_close_plan_disables_panel_and_moves_external_to_origin() {
    let mut heads = heads();
    for (i, h) in heads.values_mut().enumerate() {
        h.enabled = true;
        h.current_mode = h.preferred_mode();
        h.scale = h.auto_scale;
        h.position = if i == 0 { (0, 0) } else { (1440, 0) };
    }
    let mut overrides = BTreeMap::new();
    let mut c = OutputConfig::named("eDP-1");
    c.apply_directive(&OutputDirective::Disable, true);
    overrides.insert("eDP-1".to_string(), c);
    let plan = resolve_plan(&EngineConfig::default(), &overrides, &heads, true, None).unwrap();
    let edp = plan.iter().find(|p| p.name == "eDP-1").unwrap();
    let dp = plan.iter().find(|p| p.name == "DP-1").unwrap();
    assert!(!edp.enabled);
    assert!(dp.enabled);
    assert_eq!(dp.position, (0, 0));
}

#[test]
fn a_refused_mode_falls_back_step_by_step() {
    let modes = vec![
        mode(3840, 2160, 60_000, true),
        mode(3840, 2160, 23_976, false),
        mode(3840, 2160, 30_000, false),
        mode(2560, 1440, 144_000, false),
        mode(2560, 1440, 59_951, false),
        mode(1920, 1080, 60_000, false),
    ];
    let mut h = head("DP-1", 0, modes.clone(), 1.0);
    let want = modes[0];
    assert_eq!(h.usable_mode(want), want);
    let mut tried = vec![want];
    while h.refused.len() < modes.len() {
        h.refused.push(*tried.last().unwrap());
        let next = h.usable_mode(want);
        if h.is_refused(&next) {
            break;
        }
        tried.push(next);
    }
    let sizes: Vec<_> = tried.iter().map(|m| (m.width, m.refresh_mhz)).collect();
    // Not 1440p at 144 Hz, which needs more than the refused one. Films' rates come last.
    assert_eq!(
        sizes,
        [
            (3840, 60_000),
            (3840, 30_000),
            (2560, 59_951),
            (1920, 60_000),
            (3840, 23_976)
        ]
    );
    // With all refused, the last one tried stays.
    assert_eq!(h.usable_mode(want).refresh_mhz, 23_976);
}

#[test]
fn a_plan_leaves_out_refused_modes_also_from_the_config() {
    let mut heads = heads();
    let mut cfg = EngineConfig::default();
    cfg.output_entry_mut("DP-1").mode = Some(OutputModeConfig {
        width: 2560,
        height: 1440,
        refresh_mhz: Some(144_000),
    });
    let chosen = |heads: &BTreeMap<_, _>| {
        let plan = resolve_plan(&cfg, &BTreeMap::new(), heads, false, None).unwrap();
        (plan[0].mode.refresh_mhz, plan[1].mode.refresh_mhz)
    };
    assert_eq!(chosen(&heads), (120_000, 143_912));
    let dp = heads.get_mut("DP-1").unwrap();
    dp.refused.push(mode(2560, 1440, 143_912, false));
    assert_eq!(chosen(&heads), (120_000, 59_951));
}

#[test]
fn a_mode_the_monitor_lacks_costs_only_the_mode() {
    let mut cfg = EngineConfig::default();
    let dp = cfg.output_entry_mut("DP-1");
    dp.scale = Some(1.5);
    dp.position = Some((5000, 0));
    dp.mode = Some(OutputModeConfig {
        width: 640,
        height: 480,
        refresh_mhz: None,
    });
    let plan = resolve_plan(&cfg, &BTreeMap::new(), &heads(), false, None).unwrap();
    let dp = &plan[1];
    assert_eq!(
        (dp.mode.width, dp.scale, dp.position),
        (2560, 1.5, (5000, 0))
    );
}

#[test]
fn a_port_read_again_tells_monitors_and_modes_apart() {
    let old = heads().remove("DP-1").unwrap();
    assert_eq!(old.reread(&old.clone()), Reread::Same);
    let mut fewer = old.clone();
    fewer.modes.pop();
    assert_eq!(old.reread(&fewer), Reread::NewModes);
    let other = HeadInfo {
        serial: "S2".into(),
        ..old.clone()
    };
    assert_eq!(old.reread(&other), Reread::OtherMonitor);
    // A dock that loses the EDID for a moment is not another monitor; one that was slow is.
    let silent = HeadInfo {
        make: "Unknown".into(),
        model: "DP-1".into(),
        ..fewer.clone()
    };
    assert_eq!(old.reread(&silent), Reread::NewModes);
    assert_eq!(silent.reread(&old), Reread::OtherMonitor);
}
