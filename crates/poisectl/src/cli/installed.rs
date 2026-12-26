//! Which Poise runs, and which ones are installed: an update of one that does not run changes
//! nothing, and nobody sees why.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Every other Poise that `PATH` finds: where, and the file behind the links. The first one is what
/// a shell, and so the next login, starts.
fn found_in(path: &std::ffi::OsStr) -> Vec<(PathBuf, PathBuf)> {
    let mut found: Vec<(PathBuf, PathBuf)> = Vec::new();
    for dir in std::env::split_paths(path) {
        let at = dir.join("poise");
        if let Ok(file) = at.canonicalize()
            && file.is_file()
            && !found.iter().any(|(_, other)| *other == file)
        {
            found.push((at, file));
        }
    }
    found
}

/// What runs and what is installed, and what somebody should know about it. `host` is the answer
/// of `poise-host ctl status`, or `Null` without a host.
pub fn installed(path: &std::ffi::OsStr, host: &Value) -> (String, Vec<String>) {
    let (mut text, mut notes) = (String::new(), Vec::new());
    let found = found_in(path);
    for (at, file) in &found {
        text.push_str(&format!(
            "installed: {} -> {}\n",
            at.display(),
            file.display()
        ));
    }
    if found.len() > 1 {
        let at: Vec<String> = found.iter().map(|f| f.0.display().to_string()).collect();
        notes.push(format!(
            "More than one Poise is installed: {}. A login starts the first, and an update of \
             another one changes nothing. Keep one: see \"Update\" in docs/INSTALL.md.",
            at.join(", ")
        ));
    }
    if let (Some(runs), Some(given)) = (host["command"][0].as_str(), host["given"][0].as_str()) {
        text.push_str(&format!("runs: {runs}, started as {given}\n"));
        let next = Path::new(given).canonicalize();
        if next.is_ok_and(|next| next != Path::new(runs)) {
            notes.push(format!(
                "The Poise that runs is not the one in {given} now. `poise-host ctl switch` \
                 starts that one, and your apps stay open."
            ));
        }
    }
    (text, notes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::symlink;

    #[test]
    fn two_builds_and_an_update_that_waits_are_named() {
        let tmp = tempfile::tempdir().expect("dir");
        let dir = |name: &str| {
            let dir = tmp.path().canonicalize().expect("dir").join(name);
            std::fs::create_dir_all(&dir).expect("dir");
            dir
        };
        let (old, new) = (dir("old").join("poise"), dir("new").join("poise"));
        for file in [&old, &new] {
            std::fs::write(file, "").expect("write");
        }
        let (profile, system, user) = (dir("profile"), dir("system"), dir("user"));
        symlink(&old, profile.join("poise")).expect("link");
        for same in [&system, &user] {
            symlink(&new, same.join("poise")).expect("link");
        }
        let host = |runs: &Path, given: &Path| json!({"command": [runs], "given": [given]});
        let path = |dirs: &[&PathBuf]| std::env::join_paths(dirs).expect("PATH");

        // Two places with the same build are one Poise.
        let one = path(&[&system, &user]);
        let current = host(&new, &system.join("poise"));
        let (text, notes) = installed(&one, &current);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(text.matches("installed:").count(), 1, "{text}");
        assert!(installed(&one, &Value::Null).1.is_empty());

        let (_, notes) = installed(&one, &host(&old, &system.join("poise")));
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("ctl switch"), "{notes:?}");

        let both = path(&[&profile, &system]);
        let (_, notes) = installed(&both, &host(&old, &profile.join("poise")));
        assert_eq!(notes.len(), 1, "{notes:?}");
        let (first, second) = (notes[0].find("/profile/"), notes[0].find("/system/"));
        assert!(first.is_some() && first < second, "{notes:?}");
    }
}
