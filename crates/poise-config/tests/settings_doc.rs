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
    let src = include_str!("../src/sway/directive.rs");
    let names = arms(
        src,
        "match d.name {",
        "\n            word if is_word_of_sway_only",
        12,
    );
    assert!(names.len() >= 40, "{names:?}");
    assert_documented(&names);
}

/// These are not arms of the parser: `Setting::parse` reads them.
#[test]
fn every_setting_of_the_look_is_documented() {
    let names = poise_types::Setting::NAMES.iter();
    let names: Vec<String> = names.map(ToString::to_string).collect();
    assert_documented(&names);
    assert_documented(&poise_types::Setting::EDGE_KEYS.map(str::to_owned));
}

/// The defaults in the table of `poise_edge` are the ones a config without it gets.
#[test]
fn the_settings_of_edge_have_the_defaults_shown() {
    let now = |src: &str| {
        let parsed = parse_sway_config_with_base(src, None, None);
        assert_eq!(parsed.warnings, [], "{src}");
        parsed
            .config
            .appearance
            .settings_now(poise_config::LookKind::Edge)
    };
    let table = DOC.split_once("| In `poise_edge` |").expect("the table").1;
    let rows = table.lines().skip(2).take_while(|l| l.starts_with("| `"));
    let mut seen = 0;
    for row in rows {
        let cells: Vec<&str> = row.split(" | ").collect();
        let key = cells[0].trim_matches(['|', ' ', '`']);
        seen += 1;
        if key != "animation move" {
            let set = format!("poise_edge {key} {}", cells[2].trim_matches('`'));
            assert_eq!(now(&set), now(""), "{row}");
        }
    }
    assert_eq!(seen, 12);
}

#[test]
fn every_command_is_documented() {
    let src = include_str!("../../poise-wm/src/command/parse.rs");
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
    // What only answers that the config has it, or that Poise does not.
    for list in ["const CONFIG_ONLY", "const NOT_HERE"] {
        let src = include_str!("../../poise-wm/src/command/elsewhere.rs");
        let list = src.split_once(list).expect("the list");
        let list = list.1.split_once("];").expect("its end").0;
        names.extend(list.split('"').skip(1).step_by(2).map(str::to_owned));
    }
    assert!(names.len() > 55, "{names:?}");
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
        // A list, which is empty by default.
        if name.starts_with("poise_keep_ready") {
            continue;
        }
        let set = format!("{name} {}", default.trim_matches('`'));
        let set = parse_sway_config_with_base(&set, None, None);
        assert_eq!(set.warnings, [], "{row}");
        assert_eq!(set.config, empty, "{row}");
        seen += 1;
    }
    assert_eq!(seen, 6);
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
