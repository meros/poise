//! `unbindsym`, `unbindcode` and `unbindswitch`, by the rules of sway's `commands/bind.c`.

use poise_config::PoiseConfig;
use poise_config::sway::{parse_sway_config_file, parse_sway_config_with_base};

/// The commands that are still bound, and the errors.
fn read(src: &str) -> (Vec<String>, Vec<String>) {
    let parsed = parse_sway_config_with_base(src, None, None);
    let errors = parsed.warnings.iter().filter(|w| w.error);
    (
        bound(&parsed.config),
        errors.map(ToString::to_string).collect(),
    )
}

fn bound(config: &PoiseConfig) -> Vec<String> {
    let keys = config.custom_keybindings.iter().map(|b| &b.raw_command);
    let mouse = config.mouse_bindings.iter().map(|b| &b.raw_command);
    keys.chain(mouse).cloned().collect()
}

/// Each pair is a binding and an `unbind` for it. `dev/run-sway-parity.sh` does not run these:
/// `sway --validate` agrees with every line.
const TAKEN: &[(&str, &str)] = &[
    ("bindsym Mod4+x", "unbindsym Mod4+x"),
    ("bindsym Mod4+Shift+x", "unbindsym Shift+Mod4+X"),
    ("bindsym Super+Prior", "unbindsym Mod4+Page_Up"),
    ("bindsym --no-repeat x", "unbindsym x"),
    ("bindsym --no-warn x", "unbindsym --no-warn x"),
    (
        "bindsym --release --locked x",
        "unbindsym --locked --release x",
    ),
    ("bindsym --inhibited x", "unbindsym --inhibited x"),
    ("bindsym --to-code x", "unbindsym --to-code x"),
    (
        "bindsym --input-device=1:1:kbd x",
        "unbindsym --input-device=1:1:kbd x",
    ),
    ("bindsym --input-device=* x", "unbindsym x"),
    ("bindcode Mod4+53", "unbindcode Mod4+53"),
    ("bindcode --to-code 53", "unbindcode 53"),
    ("bindsym Mod4+button1", "unbindsym Mod4+button1"),
    ("bindsym button3", "unbindsym BTN_RIGHT"),
    (
        "bindsym --whole-window button4",
        "unbindsym --whole-window button4",
    ),
    (
        "bindsym --whole-window --exclude-titlebar button4",
        "unbindsym --exclude-titlebar --whole-window button4",
    ),
    ("bindcode 272", "unbindcode 272"),
];

const STAYS: &[(&str, &str)] = &[
    ("bindsym Mod4+x", "unbindsym x"),
    ("bindsym Mod4+x", "unbindsym Mod4+y"),
    ("bindsym --release x", "unbindsym x"),
    ("bindsym x", "unbindsym --release x"),
    ("bindsym --locked x", "unbindsym x"),
    ("bindsym --inhibited x", "unbindsym x"),
    ("bindsym --to-code x", "unbindsym x"),
    ("bindsym --input-device=1:1:kbd x", "unbindsym x"),
    ("bindsym x", "unbindsym --input-device=1:1:kbd x"),
    ("bindsym x", "unbindcode 53"),
    ("bindcode 53", "unbindsym x"),
    ("bindsym button1", "unbindcode 272"),
    ("bindsym --whole-window button4", "unbindsym button4"),
    (
        "bindsym --border button4",
        "unbindsym --whole-window button4",
    ),
    ("bindsym --locked button4", "unbindsym button4"),
];

#[test]
fn a_binding_goes_when_keys_and_flags_are_the_same() {
    for (bind, unbind) in TAKEN {
        let src = format!("{bind} nop\n{unbind}");
        assert_eq!(read(&src), (vec![], vec![]), "{src}");
    }
    for (bind, unbind) in STAYS {
        let src = format!("{bind} nop\n{unbind}");
        let (bound, errors) = read(&src);
        assert_eq!(bound, ["nop"], "{src}");
        assert_eq!(errors.len(), 1, "{src}");
        assert!(errors[0].contains("no line before this one"), "{errors:?}");
    }
}

/// `--tap` is only Poise's.
#[test]
fn a_tap_and_a_press_of_one_key_are_two_bindings() {
    let both = "bindsym --tap Super_L nop tap\nbindsym Super_L nop press\n";
    let (left, errors) = read(&format!("{both}unbindsym --tap Super_L"));
    assert_eq!((left, errors), (vec!["nop press".into()], vec![]));
    let (left, errors) = read(&format!("{both}unbindsym Super_L"));
    assert_eq!((left, errors), (vec!["nop tap".into()], vec![]));
}

#[test]
fn only_what_came_before_goes_and_the_others_stay() {
    let src = "bindsym a nop 1\nbindsym b nop 2\nbindsym a nop 3\nunbindsym a\nbindsym a nop 4\n";
    let (left, errors) = read(src);
    assert_eq!(left, ["nop 2", "nop 4"]);
    assert_eq!(errors, [""; 0]);
    let errors = read("unbindsym a\nbindsym a nop").1;
    assert_eq!(errors.len(), 1);
}

#[test]
fn a_mode_has_bindings_of_its_own_to_take_away() {
    let src = "bindsym x nop default\nmode \"m\" {\n  bindsym x nop mode\n  bindsym y nop y\n  \
               unbindsym x\n}";
    let (left, errors) = read(src);
    assert_eq!(left, ["nop default", "nop y"]);
    assert_eq!(errors, [""; 0]);
    let errors = read("bindsym x nop\nmode \"m\" {\n  unbindsym x\n}").1;
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("in mode 'm'"), "{errors:?}");
}

#[test]
fn a_key_of_an_included_file_goes() {
    let dir = tempfile::tempdir().expect("a folder");
    let main = dir.path().join("config");
    std::fs::write(
        dir.path().join("shared"),
        "bindsym Mod4+x nop\nbindsym Mod4+y nop y\n",
    )
    .expect("written");
    std::fs::write(&main, "set $mod Mod4\ninclude shared\nunbindsym $mod+x\n").expect("written");
    let parsed = parse_sway_config_file(&main).expect("read");
    assert_eq!(parsed.warnings, []);
    assert_eq!(bound(&parsed.config), ["nop y"]);
}

#[test]
fn a_switch_needs_the_same_state_and_lock() {
    let left = |src: &str| {
        let parsed = parse_sway_config_with_base(src, None, None);
        let errors = parsed.warnings.iter().filter(|w| w.error).count();
        (parsed.config.switch_bindings.len(), errors)
    };
    let bind = "bindswitch --locked lid:on nop\n";
    assert_eq!(left(&format!("{bind}unbindswitch --locked lid:on")), (0, 0));
    assert_eq!(
        left(&format!("{bind}unbindswitch --reload --locked lid:on")),
        (0, 0)
    );
    for other in [
        "lid:on",
        "--locked lid:off",
        "--locked lid:toggle",
        "--locked tablet:on",
    ] {
        assert_eq!(
            left(&format!("{bind}unbindswitch {other}")),
            (1, 1),
            "{other}"
        );
    }
}

#[test]
fn a_line_with_a_mistake_says_what_it_should_be() {
    for (src, part) in [
        ("unbindsym", "expected `[flags] <keys>`"),
        ("unbindsym --release", "expected `[flags] <keys>`"),
        ("unbindsym Mod4", "no key besides modifiers"),
        ("unbindsym nosuchkey", "`nosuchkey`"),
        (
            "unbindswitch lid",
            "expected `[--locked] <lid|tablet>:<on|off|toggle>`",
        ),
        ("bindsym x", "expected `[flags] <keys> <command>`"),
        (
            "bindswitch lid:on",
            "expected `[--locked] <lid|tablet>:<on|off|toggle> <command>`",
        ),
    ] {
        let errors = read(src).1;
        assert_eq!(errors.len(), 1, "{src}: {errors:?}");
        assert!(errors[0].contains(part), "{src}: {errors:?}");
    }
}
