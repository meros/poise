//! docs/PANELS.md is what a panel is written against, so it and the code say the same.

use poise_ipc::IpcVersion;
use poise_ipc::features::FEATURES;
use poise_wm::WmState;

fn page() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/PANELS.md");
    std::fs::read_to_string(path).expect("docs/PANELS.md")
}

#[test]
fn the_page_explains_every_feature_and_no_other() {
    let page = page();
    let told: Vec<&str> = page
        .lines()
        .filter_map(|line| line.strip_prefix("### `")?.strip_suffix('`'))
        .collect();
    assert_eq!(told, FEATURES);
}

/// Every effect that the page promises is taken, without a warning.
#[test]
fn every_effect_on_the_page_works() {
    let page = page();
    let rows = page
        .lines()
        .filter_map(|line| line.strip_prefix("| `")?.split_once("` | "));
    let mut seen = 0;
    for (names, rest) in rows {
        let example = rest.rsplit('`').nth(1).unwrap_or_default();
        for name in names.split("`, `") {
            if !name.starts_with("liquid_glass") && !name.starts_with("blur") {
                continue;
            }
            seen += 1;
            let line = format!("layer_effects \"bar\" \"{name} {example}\"");
            let (_, told) = WmState::new().run_commands_told(&line);
            assert_eq!(told[0].result, Ok(()), "{line}");
            assert_eq!(told[0].warning, None, "{line}");
        }
    }
    assert_eq!(seen, 28, "effects on the page");
}

/// Sway's answer, and that of an older Poise, promises nothing.
#[test]
fn an_answer_without_the_list_promises_nothing() {
    let sway = r#"{"major":1,"minor":11,"patch":0,"human_readable":"1.11","variant":"sway"}"#;
    let version: IpcVersion = serde_json::from_str(sway).expect("version");
    assert!(version.poise_features.is_empty());
}
