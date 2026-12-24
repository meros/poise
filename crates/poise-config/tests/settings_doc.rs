//! `docs/SETTINGS.md` names every setting and command the parsers know, with the right defaults.

use poise_config::{PoiseConfig, sway::parse_sway_config_with_base};

const DOC: &str = include_str!("../../../docs/SETTINGS.md");

/// The strings that the arms of a `match` handle: `src` from `start` to the line `end`, where the
/// arms are indented by `indent` spaces.
fn arms(src: &str, start: &str, end: &str, indent: usize) -> Vec<String> {
    let body = src.split_once(start).expect("the match").1;
    let body = body.split_once(end).expect("the last arm").0;
    let mut names = Vec::new();
    for line in body.lines() {
        let arm = line.trim_start();
        let starts = ["\"", "| \"", "name @ (\""];
        if line.len() - arm.len() != indent || !starts.iter().any(|s| arm.starts_with(s)) {
            continue;
        }
        let pattern = arm.split("=>").next().unwrap_or(arm);
        let pattern = pattern.split(" if ").next().unwrap_or(pattern);
        names.extend(pattern.split('"').skip(1).step_by(2).map(str::to_owned));
    }
    names
}

fn assert_documented(names: &[String]) {
    let missing: Vec<_> = names
        .iter()
        .filter(|n| !DOC.contains(&format!("`{n}`")) && !DOC.contains(&format!("`{n} ")))
        .collect();
    assert!(missing.is_empty(), "not in docs/SETTINGS.md: {missing:?}");
}

#[test]
fn every_setting_of_the_sway_parser_is_documented() {
    let src = include_str!("../src/sway.rs");
    let names = arms(src, "match head {", "\n                other => {", 16);
    assert!(names.len() > 40, "{names:?}");
    assert_documented(&names);
}

#[test]
fn every_command_is_documented() {
    let src = include_str!("../../poise-wm/src/command.rs");
    let mut names = arms(
        src,
        "match head.to_ascii_lowercase().as_str() {",
        "\n        _ => Err(",
        8,
    );
    assert!(names.len() > 40, "{names:?}");
    // The commands that answer only that they are gone.
    let (before, _) = src
        .split_once("=> Err(ParseCommandError::Removed(")
        .expect("the arm");
    let gone = &before[before.rfind("name @ (").expect("its names")..];
    names.retain(|n| !gone.contains(&format!("\"{n}\"")));
    let dropped = src.split_once("const READ_AND_DROPPED").expect("the list");
    let dropped = dropped.1.split_once("];").expect("its end").0;
    names.extend(dropped.split('"').skip(1).step_by(2).map(str::to_owned));
    assert!(names.len() > 70, "{names:?}");
    assert_documented(&names);
}

/// The same keys and values; the page writes an `f32` with fewer digits.
fn same(shown: &toml::Value, real: &toml::Value) -> bool {
    use toml::Value::{Array, Float, Table};
    match (shown, real) {
        (Float(a), Float(b)) => (a - b).abs() < 1e-6,
        (Array(a), Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        (Table(a), Table(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|b| same(v, b)))
        }
        (a, b) => a == b,
    }
}

#[test]
fn the_toml_block_is_the_defaults() {
    let block = DOC.split_once("```toml\n").expect("a TOML block").1;
    let block = block.split_once("```").expect("its end").0;
    let shown: toml::Table = toml::from_str(block).expect("valid TOML");
    let text = PoiseConfig::default().to_toml_string();
    let real: toml::Table = toml::from_str(&text).expect("valid TOML");
    assert!(
        same(&shown.into(), &real.into()),
        "docs/SETTINGS.md differs from the defaults, which are:\n{text}"
    );
}

/// The defaults in the first table are the ones a sway config without the setting gets.
#[test]
fn poises_own_settings_have_the_defaults_shown() {
    let empty = parse_sway_config_with_base("", None, None).config;
    let mut seen = 0;
    for row in DOC.lines().filter(|l| l.starts_with("| `")) {
        let cells: Vec<&str> = row.split(" | ").collect();
        let [name, _, default, _] = cells[..] else {
            continue;
        };
        let name = name.trim_matches(['|', ' ', '`']);
        if !name.starts_with("poise_") && !matches!(name, "floating_snap" | "settle_hold_ms") {
            continue;
        }
        let set = format!("{name} {}", default.trim_matches('`'));
        let set = parse_sway_config_with_base(&set, None, None);
        assert_eq!(set.warnings, [], "{row}");
        assert_eq!(set.config, empty, "{row}");
        seen += 1;
    }
    assert_eq!(seen, 5);
}

/// What the page calls ignored gives a warning, and nothing else in the config changes.
#[test]
fn settings_called_ignored_give_a_warning() {
    let row = DOC
        .lines()
        .find(|l| l.starts_with("| `tiling_drag`"))
        .expect("the row of ignored settings");
    for name in row.split('`').skip(1).step_by(2) {
        let warnings = parse_sway_config_with_base(&format!("{name} x"), None, None).warnings;
        assert_eq!(warnings.len(), 1, "{name}");
        assert!(warnings[0].message.contains("not supported"), "{name}");
    }
}
