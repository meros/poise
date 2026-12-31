//! What differs between two runs, such as one on Poise and one on sway.

use std::collections::BTreeMap;

use serde_json::Value;

/// One line for each case that ended otherwise in `b` than in `a`.
#[must_use]
pub fn differences(a: &Value, b: &Value) -> Vec<String> {
    let (names, ends) = ([name(a), name(b)], [cases(a), cases(b)]);
    let mut all: Vec<_> = ends[0].keys().chain(ends[1].keys()).collect();
    all.sort();
    all.dedup();
    let mut found = Vec::new();
    for case in all {
        let end = |i: usize| ends[i].get(case);
        let verdict = |i: usize| end(i).map_or("not run", |(verdict, _)| *verdict);
        if verdict(0) == verdict(1) {
            continue;
        }
        let side = |i: usize| {
            let why = end(i).and_then(|(_, why)| *why);
            let why = why.map(|w| format!(" ({w})")).unwrap_or_default();
            format!("{} {}{why}", names[i], verdict(i))
        };
        found.push(format!("{case}: {}; {}", side(0), side(1)));
    }
    found
}

fn name(run: &Value) -> &str {
    run["compositor"].as_str().unwrap_or("no compositor")
}

/// The case to its verdict, and why.
fn cases(run: &Value) -> BTreeMap<&str, (&str, Option<&str>)> {
    let all = run["cases"].as_array().map_or(&[][..], Vec::as_slice);
    all.iter()
        .filter_map(|c| {
            Some((
                c["name"].as_str()?,
                (c["verdict"].as_str()?, c["why"].as_str()),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_what_differs_is_named() {
        let a = json!({ "compositor": "poise", "cases": [
            { "name": "lock", "verdict": "passed", "why": null },
            { "name": "popup", "verdict": "failed", "why": "It stays." },
        ]});
        let b = json!({ "compositor": "sway", "cases": [
            { "name": "lock", "verdict": "passed", "why": null },
            { "name": "popup", "verdict": "passed", "why": null },
            { "name": "blur", "verdict": "not-offered", "why": null },
        ]});
        let expected = [
            "blur: poise not run; sway not-offered",
            "popup: poise failed (It stays.); sway passed",
        ];
        assert_eq!(differences(&a, &b), expected);
    }
}
