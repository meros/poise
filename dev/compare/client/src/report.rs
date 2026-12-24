//! Turn result folders into one table. Each folder is one login: `meta.json` names the set-up,
//! `results/*.json` hold one scene run each (written by `poise-compare scene`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::stats;

/// One metric of one run.
type Runs = Vec<f64>;

#[derive(Default)]
pub struct Table {
    /// setup -> (scene, metric) -> values over runs
    pub cells: BTreeMap<String, BTreeMap<(String, String), Runs>>,
    pub setups: Vec<String>,
    pub notes: Vec<String>,
}

fn f(v: &Value, path: &[&str]) -> Option<f64> {
    let mut cur = v;
    for p in path {
        cur = cur.get(p)?;
    }
    cur.as_f64()
}

/// The metrics one run gives, by name. Order of the names is the order of the rows.
#[must_use]
pub fn metrics(r: &Value) -> Vec<(&'static str, f64)> {
    let mut out = Vec::new();
    let wall_s = f(r, &["wall_ns"]).unwrap_or(0.0) / 1e9;
    if wall_s <= 0.0 {
        return out;
    }
    let windows = r
        .get("windows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let presented: f64 = windows.iter().filter_map(|w| f(w, &["presented"])).sum();
    if let Some(c) = r.get("compositor").filter(|c| !c.is_null()) {
        let cpu = f(c, &["cpu_ns"]).unwrap_or(0.0);
        out.push(("CPU ms/s", cpu / 1e6 / wall_s));
        if presented > 0.0 {
            out.push(("CPU µs/frame", cpu / 1e3 / presented));
        }
        if c.get("gpu_available").and_then(Value::as_bool) == Some(true) {
            let gpu = f(c, &["gpu_ns"]).unwrap_or(0.0);
            out.push(("GPU ms/s", gpu / 1e6 / wall_s));
            if presented > 0.0 {
                out.push(("GPU µs/frame", gpu / 1e3 / presented));
            }
        }
        out.push((
            "wakeups/s",
            f(c, &["voluntary_ctxt"]).unwrap_or(0.0) / wall_s,
        ));
        if let Some(rss) = f(c, &["rss_kb_end"]).filter(|r| *r > 0.0) {
            out.push(("RSS MiB", rss / 1024.0));
        }
        // Memory at the end of the scene (docs/history/efficiency.md, section 1): PSS, swap and the
        // GPU memory the compositor does not share, and their sum.
        if let Some(m) = c
            .get("memory_end")
            .filter(|m| f(m, &["pss_kb"]) > Some(0.0))
        {
            let kb = |k: &str| f(m, &[k]).unwrap_or(0.0);
            let gpu_own = (kb("gpu_total_kb") - kb("gpu_shared_kb")).max(0.0);
            out.push(("PSS MiB", kb("pss_kb") / 1024.0));
            out.push(("swap MiB", kb("swap_kb") / 1024.0));
            out.push(("peak RSS MiB", kb("hwm_kb") / 1024.0));
            if kb("gpu_total_kb") > 0.0 {
                out.push(("GPU own MiB", gpu_own / 1024.0));
            }
            out.push((
                "footprint MiB",
                (kb("pss_kb") + kb("swap_kb") + gpu_own) / 1024.0,
            ));
        }
    }
    let missed: Vec<f64> = windows.iter().filter_map(|w| f(w, &["missed"])).collect();
    if !missed.is_empty() {
        out.push((
            "missed frames/min",
            missed.iter().sum::<f64>() / wall_s * 60.0,
        ));
    }
    if let Some(l) = r.get("latency").filter(|l| !l.is_null()) {
        let v: Vec<f64> = l
            .get("press_to_present_ms")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default();
        if let (Some(m), Some(p)) = (stats::median(&v), stats::quantile(&v, 0.95)) {
            out.push(("latency ms p50", m));
            out.push(("latency ms p95", p));
        }
    }
    let p = r.get("power");
    let on_battery = p
        .and_then(|p| p.get("status"))
        .and_then(Value::as_array)
        .is_some_and(|s| !s.is_empty() && s.iter().all(|x| x.as_str() == Some("Discharging")));
    let watts: Vec<f64> = p
        .and_then(|p| p.get("watts"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default();
    if on_battery && !watts.is_empty() {
        out.push(("power W", watts.iter().sum::<f64>() / watts.len() as f64));
    }
    out
}

/// Read run folders. A folder without `meta.json` takes its own name as the set-up.
pub fn load(dirs: &[PathBuf]) -> Result<Table, String> {
    let mut t = Table::default();
    for dir in dirs {
        let meta: Value = std::fs::read_to_string(dir.join("meta.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        let setup = meta
            .get("setup")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                dir.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
        if !t.setups.contains(&setup) {
            t.setups.push(setup.clone());
        }
        let rdir = dir.join("results");
        let mut files: Vec<PathBuf> = std::fs::read_dir(&rdir)
            .map_err(|e| format!("{}: {e}", rdir.display()))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        files.sort();
        for file in files {
            let r: Value = serde_json::from_str(
                &std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?,
            )
            .map_err(|e| format!("{}: {e}", file.display()))?;
            let scene = r
                .get("scene")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            if r.get("errors")
                .and_then(Value::as_array)
                .is_some_and(|e| !e.is_empty())
            {
                t.notes.push(format!(
                    "{setup} {}: errors {}",
                    file.display(),
                    r["errors"]
                ));
            }
            for (m, v) in metrics(&r) {
                t.cells
                    .entry(setup.clone())
                    .or_default()
                    .entry((scene.clone(), m.to_string()))
                    .or_default()
                    .push(v);
            }
        }
    }
    Ok(t)
}

fn num(v: f64) -> String {
    if v.abs() >= 100.0 {
        format!("{v:.0}")
    } else if v.abs() >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

/// The Markdown table. `reference` is the column the others are compared with (default: the
/// first set-up). A cell reads `median (spread %)`; in the other columns the change against the
/// reference follows, or `≈ not real` when the runs' ranges overlap.
#[must_use]
pub fn render(t: &Table, reference: Option<&str>) -> String {
    let reference = reference
        .map(str::to_string)
        .or_else(|| t.setups.first().cloned())
        .unwrap_or_default();
    let mut setups = vec![reference.clone()];
    setups.extend(t.setups.iter().filter(|s| **s != reference).cloned());
    let mut rows: Vec<(String, String)> =
        t.cells.values().flat_map(|m| m.keys().cloned()).collect();
    rows.sort();
    rows.dedup();
    let mut s = String::new();
    let _ = writeln!(s, "| Scene | Metric | {} |", setups.join(" | "));
    let _ = writeln!(s, "|---|---|{}", "---:|".repeat(setups.len()));
    let empty = BTreeMap::new();
    for key in &rows {
        let base = t.cells.get(&reference).unwrap_or(&empty).get(key);
        let mut cells = Vec::new();
        for (i, setup) in setups.iter().enumerate() {
            let Some(v) = t.cells.get(setup).and_then(|m| m.get(key)) else {
                cells.push("—".to_string());
                continue;
            };
            let m = stats::median(v).unwrap_or(f64::NAN);
            let sp = stats::spread(v).unwrap_or(f64::NAN);
            let mut c = format!("{} ({:.0}%, n={})", num(m), sp * 100.0, v.len());
            if i > 0
                && let Some(b) = base
            {
                let bm = stats::median(b).unwrap_or(f64::NAN);
                if v.len() < 2 || b.len() < 2 {
                    c.push_str(" · too few runs");
                } else if stats::differs(v, b) {
                    let pct = if bm == 0.0 {
                        f64::INFINITY
                    } else {
                        (m - bm) / bm.abs() * 100.0
                    };
                    let _ = write!(c, " · **{pct:+.0}%**");
                } else {
                    c.push_str(" · ≈ not real");
                }
            }
            cells.push(c);
        }
        let _ = writeln!(s, "| {} | {} | {} |", key.0, key.1, cells.join(" | "));
    }
    s.push_str(&format!(
        "\nReference column: `{reference}`. A change is printed only when the ranges of the runs \
         do not overlap; otherwise it is smaller than the spread and marked `≈ not real`. \
         Lower is better for every metric.\n"
    ));
    for n in &t.notes {
        let _ = writeln!(s, "\n- {n}");
    }
    s
}

pub fn main(dirs: &[PathBuf], reference: Option<&str>) -> Result<String, String> {
    if dirs.is_empty() {
        return Err("report: give one or more run folders".into());
    }
    for d in dirs {
        if !Path::new(d).is_dir() {
            return Err(format!("report: {} is not a folder", d.display()));
        }
    }
    Ok(render(&load(dirs)?, reference))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(cpu_ns: f64, presented: u64) -> Value {
        json!({
            "scene": "scroll",
            "wall_ns": 1e9,
            "compositor": {"cpu_ns": cpu_ns, "gpu_ns": 0.0, "gpu_available": false, "voluntary_ctxt": 10},
            "windows": [{"presented": presented, "missed": 1}],
            "power": {"status": ["Charging"], "watts": [5.0]},
            "errors": [],
        })
    }

    #[test]
    fn metrics_per_run() {
        let m: BTreeMap<_, _> = metrics(&run(2e6, 100)).into_iter().collect();
        assert_eq!(m["CPU ms/s"], 2.0);
        assert_eq!(m["CPU µs/frame"], 20.0);
        assert_eq!(m["wakeups/s"], 10.0);
        assert_eq!(m["missed frames/min"], 60.0);
        assert!(!m.contains_key("power W"), "not on battery");
    }

    #[test]
    fn table_marks_overlap_as_not_real() {
        let dir = tempfile::tempdir().unwrap();
        let mk = |name: &str, cpus: &[f64]| {
            let d = dir.path().join(name);
            std::fs::create_dir_all(d.join("results")).unwrap();
            std::fs::write(d.join("meta.json"), json!({"setup": name}).to_string()).unwrap();
            for (i, c) in cpus.iter().enumerate() {
                std::fs::write(
                    d.join(format!("results/{i}.json")),
                    run(*c, 100).to_string(),
                )
                .unwrap();
            }
            d
        };
        let a = mk("poise", &[1e6, 1.1e6, 1.2e6]);
        let b = mk("sway", &[2e6, 2.1e6, 2.2e6]);
        let c = mk("niri", &[1.15e6, 1.3e6, 1.4e6]);
        let out = main(&[a, b, c], None).unwrap();
        let cpu = out.lines().find(|l| l.contains("CPU ms/s")).unwrap();
        assert!(cpu.contains("**+91%**"), "{cpu}");
        assert!(cpu.contains("≈ not real"), "{cpu}");
    }
}
