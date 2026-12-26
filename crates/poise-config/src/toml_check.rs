//! The values of a TOML config that a setting does not take, and the keys that are no setting. As
//! in the sway syntax, each one is an error with its line, and the rest of the file counts.

use std::collections::BTreeMap;

use poise_types::{BadValue, Setting};
use poise_wm::parse_gap;
use toml::{Table, Value};

use crate::{ConfigWarning, PoiseConfig};

/// Keys of `[appearance]` and its tables, and the settings with the same values.
const APPEARANCE: [(&[&str], &str); 24] = [
    (&["border_width"], "default_border pixel"),
    (&["floating_border_width"], "default_floating_border pixel"),
    (&["corner_radius"], "corner_radius"),
    (&["smart_corner_radius"], "smart_corner_radius"),
    (&["corner_exponent"], "poise_edge corner_shape"),
    (&["open_scale"], "poise_edge open_scale"),
    (&["animation_duration_ms"], "animation_duration_ms"),
    (&["blur", "enabled"], "blur"),
    (&["blur", "xray"], "blur_xray"),
    (&["blur", "passes"], "blur_passes"),
    (&["blur", "radius"], "blur_radius"),
    (&["blur", "noise"], "blur_noise"),
    (&["blur", "brightness"], "blur_brightness"),
    (&["blur", "contrast"], "blur_contrast"),
    (&["blur", "saturation"], "blur_saturation"),
    (&["shadow", "enabled"], "shadows"),
    (&["shadow", "blur_radius"], "shadow_blur_radius"),
    (&["shadow", "offset"], "shadow_offset"),
    (&["dim", "amount"], "default_dim_inactive"),
    (&["edge", "animation", "open"], "poise_edge animation open"),
    (
        &["edge", "animation", "close"],
        "poise_edge animation close",
    ),
    (&["edge", "animation", "move"], "poise_edge animation move"),
    (&["edge", "animation", "ring"], "poise_edge animation ring"),
    (&["font"], "font"),
];

/// Remove what no setting takes from `file`, whose text is `src`.
pub(crate) fn take_bad_values(src: &str, file: &mut Table) -> Vec<ConfigWarning> {
    let mut checks: Vec<(Vec<String>, String)> = Vec::new();
    let owned = |path: &[&str]| path.iter().map(ToString::to_string).collect::<Vec<_>>();
    for (path, setting) in APPEARANCE {
        checks.push((
            owned(&[&["appearance"], path].concat()),
            setting.to_string(),
        ));
    }
    for key in keys(file, &["appearance", "edge"]) {
        if key != "animation" {
            let setting = format!("poise_edge {key}");
            checks.push((owned(&["appearance", "edge", &key]), setting));
        }
    }
    checks.push((owned(&["layout", "inner_gap"]), "gaps inner".to_string()));
    checks.push((owned(&["layout", "outer_gap"]), "gaps outer".to_string()));
    for side in keys(file, &["layout", "side_gaps"]) {
        let path = owned(&["layout", "side_gaps", &side]);
        checks.push((path, format!("gaps {side}")));
    }
    for workspace in keys(file, &["workspace_gaps"]) {
        for kind in keys(file, &["workspace_gaps", &workspace]) {
            let path = owned(&["workspace_gaps", &workspace, &kind]);
            checks.push((path, format!("gaps {kind}")));
        }
    }

    let defaults = PoiseConfig::default();
    let now = defaults.appearance.settings_now(defaults.appearance.look);
    let mut warnings = Vec::new();
    for (path, setting) in checks {
        let Some((key, tables)) = path.split_last() else {
            continue;
        };
        let Some(table) = table_at(file, tables) else {
            continue;
        };
        let Some(value) = table.get(key).map(text) else {
            continue;
        };
        let Err(bad) = check(&setting, &value) else {
            continue;
        };
        table.remove(key);
        let keeping = match bad.name.as_str() {
            "gaps inner" => Some(defaults.layout.inner_gap.to_string()),
            "gaps outer" => Some(defaults.layout.outer_gap.to_string()),
            name => now.get(name).cloned(),
        };
        let keeping = keeping.map_or(String::new(), |now| format!(", keeping {now}"));
        warnings.push(ConfigWarning {
            file: None,
            line: line_of(src, tables, key),
            directive: format!("{} = {value}", path.join(".")),
            message: format!("{}{keeping}", bad.expects),
            error: true,
        });
    }
    warnings.sort_by_key(|w| w.line);
    warnings
}

/// Settings that Poise had once. A file that still has one is right, and nothing reads it.
const GONE: [(&str, &str); 3] = [
    (
        "appearance.tab_bar_height",
        "the font gives the height of titles",
    ),
    (
        "appearance.unfocused_border",
        "`client.unfocused` has the colour",
    ),
    (
        "mouse_warping",
        "the pointer stays where it is when the focus moves",
    ),
];

/// `path` (`layout.outputs.0.name`) is in the file and nothing reads it.
pub(crate) fn unknown_key(src: &str, path: &str) -> ConfigWarning {
    let keys: Vec<String> = path
        .split('.')
        .filter(|k| *k != "?")
        .map(str::to_string)
        .collect();
    let (key, tables) = keys.split_last().map_or(("", &[][..]), |(k, t)| (k, t));
    let gone = GONE.iter().find(|(name, _)| *name == path);
    ConfigWarning {
        file: None,
        line: line_of(src, tables, key),
        directive: keys.join("."),
        message: match gone {
            Some((_, instead)) => format!("has no effect in Poise: {instead}"),
            None => "no setting has this name".to_string(),
        },
        error: gone.is_none(),
    }
}

fn check(setting: &str, value: &str) -> Result<(), BadValue> {
    let words: Vec<&str> = setting.split(' ').chain(value.split(' ')).collect();
    match Setting::parse(words[0], &words[1..]) {
        Some(result) => result.map(drop),
        None => parse_gap(&words[1..]).map(drop),
    }
}

/// `value` as it is written in the sway syntax.
fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(text).collect::<Vec<_>>().join(" "),
        other => other.to_string(),
    }
}

fn table_at<'a>(file: &'a mut Table, path: &[impl AsRef<str>]) -> Option<&'a mut Table> {
    path.iter().try_fold(file, |table, key| {
        table.get_mut(key.as_ref())?.as_table_mut()
    })
}

fn keys(file: &mut Table, path: &[&str]) -> Vec<String> {
    table_at(file, path).map_or(Vec::new(), |t| t.keys().cloned().collect())
}

/// The line of `key` in the table `tables`, counted from 1; the first line when it is written in
/// a way that this does not know.
fn line_of(src: &str, tables: &[String], key: &str) -> usize {
    let plain = |s: &str| -> String { s.chars().filter(|c| !"\"' []".contains(*c)).collect() };
    let whole = |s: &[String]| plain(&s.join("."));
    let full = whole(&[tables, &[key.to_string()]].concat());
    let mut section = String::new();
    // How many `[[array]]` headers there were of each name.
    let mut arrays: BTreeMap<String, usize> = BTreeMap::new();
    let mut best = (0, 1);
    for (index, line) in src.lines().enumerate() {
        let line = line.trim();
        if line.starts_with('[') {
            section = plain(line.split('#').next().unwrap_or(line));
            if line.starts_with("[[") {
                let count = arrays.entry(section.clone()).or_default();
                section = format!("{section}.{count}");
                *count += 1;
            } else if let Some((array, count)) = arrays
                .iter()
                .find(|(array, _)| section.starts_with(&format!("{array}.")))
            {
                let rest = &section[array.len()..];
                section = format!("{array}.{}{rest}", count - 1);
            }
            // A table that is itself unknown.
            if full == section || full.starts_with(&format!("{section}.")) {
                best = best.max((section.len(), index + 1));
            }
            continue;
        }
        let Some((left, _)) = line.split_once('=') else {
            continue;
        };
        let here = if section.is_empty() {
            plain(left)
        } else {
            format!("{section}.{}", plain(left))
        };
        if here == full {
            return index + 1;
        }
        // An inline table that holds it.
        if full.starts_with(&format!("{here}.")) && here.len() > best.0 {
            best = (here.len(), index + 1);
        }
    }
    best.1
}

#[cfg(test)]
mod tests {
    use crate::PoiseConfig;

    #[test]
    fn a_bad_value_is_an_error_and_the_rest_counts() {
        let src = "\
[layout]
inner_gap = -5.0
outer_gap = 501
side_gaps = { top = 900, left = -3 }
[appearance]
corner_radius = 200
border_width = 3
edge = { lines = false, tone = \"grey\", sparkle = 1 }
[appearance.shadow]
offset = [0.0, 100.0]
[appearance.edge.animation]
open = 0
close = \"off\"
[workspace_gaps.\"7\"]
inner = 600
";
        let config = PoiseConfig::from_toml(src);
        // An inline table cannot be opened again.
        assert!(config.is_err());
        let src = src.replace("[appearance.edge.animation]", "[other]");
        let config = PoiseConfig::from_toml(&src).expect("loads");
        let shown: Vec<String> = config
            .parse_warnings
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            shown[..6],
            [
                "line 2: layout.inner_gap = -5.0: must be 0 to 500, keeping 4",
                "line 3: layout.outer_gap = 501: must be -500 to 500, keeping 0",
                "line 4: layout.side_gaps.top = 900: must be -500 to 500",
                "line 6: appearance.corner_radius = 200: must be 0 to 99, keeping 16",
                "line 8: appearance.edge.sparkle = 1: is not a setting of the edge look: it has \
                 lone_ring, next_window, lines, tone, corner_shape, shadows_under, tabs, \
                 open_scale and animation",
                "line 8: appearance.edge.tone = grey: must be auto, light or dark, keeping auto",
            ]
        );
        assert_eq!(shown.len(), 9, "{shown:#?}");
        assert!(shown.contains(&"line 11: other: no setting has this name".to_string()));
        assert!(config.parse_warnings.iter().all(|w| w.error));
        assert_eq!(config.layout.inner_gap, 4.0);
        assert_eq!(config.layout.side_gaps.left, Some(-3.0));
        assert_eq!(config.appearance.border_width, 3.0);
        assert!(!config.appearance.edge.lines);
        assert!(config.workspace_gaps["7"].is_empty());

        let src = "[appearance.edge.animation]\nopen = 0\nclose = \"off\"\n";
        let config = PoiseConfig::from_toml(src).expect("loads");
        assert_eq!(
            config.parse_warnings[0].to_string(),
            "line 2: appearance.edge.animation.open = 0: must be off, or 1 to 5000 ms, keeping 300"
        );
        assert_eq!(config.appearance.motion().close_ms, 0.0);
    }

    #[test]
    fn an_unknown_key_is_named_with_its_line() {
        let src = "\
terminl = \"foot\"
mouse_warping = \"none\"
[[outputs]]
name = \"A\"
[[outputs]]
name = \"B\"
scael = 2.0
[input.touchpad]
tapp = true
";
        let config = PoiseConfig::from_toml(src).expect("loads");
        let shown: Vec<_> = (config.parse_warnings.iter())
            .map(|w| (w.line, w.directive.as_str(), w.error))
            .collect();
        assert_eq!(
            shown,
            [
                (1, "terminl", true),
                (2, "mouse_warping", false),
                (7, "outputs.1.scael", true),
                (9, "input.touchpad.tapp", true),
            ]
        );
        assert_eq!(config.outputs.len(), 2);
    }

    #[test]
    fn a_file_that_cannot_be_read_names_the_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for (src, line) in [
            ("terminal = \"foot\"\nthis = = not\n", 2),
            ("[layout]\nsmart_gaps = \"off\"\ninner_gap = \"wide\"\n", 3),
            ("[input]\n\nrepeat_rate = \"fast\"\n", 3),
        ] {
            std::fs::write(&path, src).unwrap();
            let problems = PoiseConfig::load_without_errors(&path).expect_err(src);
            assert_eq!(problems[0].line, line, "{src}: {problems:?}");
            assert_eq!(problems[0].file.as_deref(), Some(path.as_path()));
        }
    }
}
