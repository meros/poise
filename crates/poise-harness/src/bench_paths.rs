//! Paths the baseline bench reads and writes (`benches/baseline`). Cargo runs a bench in its
//! crate's directory, so a path given relative to where `just baseline` was typed would land in
//! `crates/poise-harness`: relative paths are taken from the workspace root instead.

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_path_is_taken_from_the_workspace_root() {
        let p = resolve(Path::new("docs/baselines/v0.9.json"));
        assert_eq!(p, workspace_root().join("docs/baselines/v0.9.json"));
        assert!(p.is_file(), "{}", p.display());
        assert!(workspace_root().join("Cargo.lock").is_file());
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
}
