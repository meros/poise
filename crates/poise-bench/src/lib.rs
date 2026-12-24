//! What the baseline bench (`benches/baseline`) checks before it reads or writes a baseline.
//!
//! Cargo runs a bench in its crate's directory, so a path given relative to where
//! `just baseline` was typed would land in `crates/poise-bench`: relative paths are taken from
//! the workspace root instead. A recording whose gated counts varied between its runs (a loaded
//! machine drops frames, and work then looks smaller than it is) must not become the standard:
//! [`noisy`] names them, so that `--save` can refuse.

use std::path::{Path, PathBuf};

/// The workspace root: two levels above this crate.
#[must_use]
pub fn workspace_root() -> PathBuf {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    crate_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(crate_dir)
        .to_path_buf()
}

/// `path` as given if absolute, else under the workspace root.
#[must_use]
pub fn resolve(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace_root().join(path)
    }
}

/// Whether `path` can be written, checked before a run that takes many minutes: an existing file
/// is opened for writing (not truncated); a new one is created in an existing folder and removed
/// again.
///
/// # Errors
/// What would stop the write, with the path.
pub fn check_writable(path: &Path) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    if path.exists() {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .map(drop)
            .map_err(fail)
    } else {
        std::fs::File::create(path).map_err(fail)?;
        std::fs::remove_file(path).map_err(fail)
    }
}

/// The look that the scenes are drawn in, as a baseline names it.
pub const LOOK: &str = "edge";

/// Refuse a baseline that was not drawn in [`LOOK`]. Until 0.9 the plain scene names were the
/// look `fx`, and the files said nothing of it: comparing with them compares two looks.
///
/// # Errors
/// What is wrong with the file.
pub fn check_look(baseline: &serde_json::Value) -> Result<(), String> {
    match baseline["look"].as_str() {
        Some(LOOK) => Ok(()),
        Some(other) => Err(format!("it was drawn in the look {other}, not {LOOK}")),
        None => Err(format!(
            "it does not say that it was drawn in the look {LOOK}: it is from before 0.9"
        )),
    }
}

/// Gated metrics that may vary between runs even on a calm machine, by name prefix: they are
/// shown but never decide, so their spread does not stop a save and they do not gate.
///
/// `gles_client_commit_60hz/10/instructions`: on main (226b118f) at load 1 to 3, two runs of
/// three gave 1.93 M (spread 20 %) and 1.54 M (39 %); step 7c's gave 1.87 M (17 %) and 2.00 M
/// (0.3 %). Its frames and allocations stay gated.
pub const KNOWN_NOISY: &[&str] = &[
    "gles_tiled_resize_40hz/10/",
    "gles_client_commit_60hz/10/instructions",
];

/// Gated metrics that take one of two values from run to run with no change in the code. They are
/// shown with the value of every run, saved with them, and do not gate until they are stable.
///
/// `gles_memory/10/gpu_bytes`: 56.7 MB or 73.3 MB on main 1480c197. The cause is not known yet.
pub const TWO_STATES: &[&str] = &["gles_memory/10/gpu_bytes"];

/// Whether `name` is one of [`TWO_STATES`].
#[must_use]
pub fn two_states(name: &str) -> bool {
    TWO_STATES.contains(&name)
}

/// Whether `name` never decides: one of [`KNOWN_NOISY`] or [`TWO_STATES`].
#[must_use]
pub fn known_noisy(name: &str) -> bool {
    two_states(name) || KNOWN_NOISY.iter().any(|k| name.starts_with(k))
}

/// The gated metrics of `results` (name, spread as a fraction) whose spread is over `steady`,
/// leaving out the [`known_noisy`] ones, sorted.
pub fn noisy<'a>(
    results: impl IntoIterator<Item = (&'a str, f64)>,
    gated: impl Fn(&str) -> bool,
    steady: f64,
) -> Vec<String> {
    let mut out: Vec<String> = results
        .into_iter()
        .filter(|&(name, spread)| gated(name) && spread > steady && !known_noisy(name))
        .map(|(name, _)| name.to_string())
        .collect();
    out.sort_unstable();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_path_is_taken_from_the_workspace_root() {
        let p = resolve(Path::new("docs/baselines/v0.9.json"));
        assert_eq!(p, workspace_root().join("docs/baselines/v0.9.json"));
        // The workspace's own manifest is there (the Nix build has no docs/).
        let manifest = std::fs::read_to_string(workspace_root().join("Cargo.toml")).unwrap();
        assert!(
            manifest.contains("[workspace]"),
            "{}",
            workspace_root().display()
        );
    }

    #[test]
    fn a_baseline_in_another_look_is_refused() {
        assert!(check_look(&serde_json::json!({ "look": "edge", "metrics": {} })).is_ok());
        assert!(check_look(&serde_json::json!({ "look": "win31" })).is_err());
        assert!(check_look(&serde_json::json!({ "metrics": {} })).is_err());
    }

    #[test]
    fn an_absolute_path_is_kept() {
        assert_eq!(
            resolve(Path::new("/tmp/x.json")),
            PathBuf::from("/tmp/x.json")
        );
    }

    #[test]
    fn a_path_in_a_missing_folder_is_refused_and_a_writable_one_is_left_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        assert!(check_writable(&dir.path().join("missing/out.json")).is_err());
        let new = dir.path().join("out.json");
        assert!(check_writable(&new).is_ok());
        assert!(!new.exists(), "the check leaves no file behind");
        std::fs::write(&new, "kept").unwrap();
        assert!(check_writable(&new).is_ok());
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "kept");
    }

    #[test]
    fn a_gated_metric_that_varied_stops_a_save_unless_it_is_known_noisy() {
        let gated = |name: &str| !name.ends_with("cpu_us_median");
        let results = [
            ("open_close/1/frames", 0.02),
            ("tiled_resize_40hz/40/frames", 1.20),
            ("gles_tiled_resize_40hz/10/frames", 0.95),
            ("gles_client_commit_60hz/10/instructions", 0.39),
            ("gles_client_commit_60hz/10/frames", 0.42),
            ("open_close/1/cpu_us_median", 0.60),
            ("pointer_1000hz/40/allocations", 0.05),
            ("gles_memory/10/gpu_bytes", 0.29),
            ("gles_memory/40/gpu_bytes", 0.29),
        ];
        assert_eq!(
            noisy(results, gated, 0.05),
            vec![
                "gles_client_commit_60hz/10/frames".to_string(),
                "gles_memory/40/gpu_bytes".to_string(),
                "tiled_resize_40hz/40/frames".to_string(),
            ],
            "over 5 % and gated; 5 % itself, timings, the known noisy scene and the two-state metric do not count"
        );
    }
}
