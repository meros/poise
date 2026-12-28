//! `poise --check-config`: parse and sanity-check the config without touching any hardware.

use std::path::{Path, PathBuf};

use poise_config::{ConfigWarning, InputAction, PoiseConfig};
use poise_wm::Wallpaper;

/// Result of a config check: errors fail the check, warnings are informational.
#[derive(Debug, Default)]
pub struct ConfigReport {
    pub path: Option<PathBuf>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

fn first_word(cmd: &str) -> Option<&str> {
    cmd.split_whitespace()
        .find(|w| !w.contains('=') && *w != "exec" && *w != "env")
}

fn on_path(bin: &str) -> bool {
    if bin.contains('/') {
        return Path::new(bin).exists();
    }
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
}

/// Check an already-parsed config.
#[must_use]
pub fn check(config: &PoiseConfig, path: Option<PathBuf>) -> ConfigReport {
    let mut report = ConfigReport {
        path,
        ..ConfigReport::default()
    };
    for problem in &config.parse_warnings {
        let list = if problem.error {
            &mut report.errors
        } else {
            &mut report.warnings
        };
        list.push(problem.to_string());
    }
    if let Err(err) = config.validate() {
        report.errors.push(err.to_string());
    }
    if let Some(bin) = first_word(&config.terminal)
        && !on_path(bin)
    {
        report
            .warnings
            .push(format!("terminal `{bin}` is not on PATH"));
    }
    match (&config.wallpaper.path, config.wallpaper.wallpaper()) {
        (_, Some(Wallpaper::Image(path))) if !path.exists() => report
            .warnings
            .push(format!("wallpaper {} does not exist", path.display())),
        (Some(source), None) => report.warnings.push(format!(
            "wallpaper `{}` is not a #rrggbb colour",
            source.display()
        )),
        _ => {}
    }
    if !config.custom_keybindings.is_empty()
        && !config
            .custom_keybindings
            .iter()
            .any(|b| b.action == InputAction::Quit)
    {
        report.warnings.push(
            "no keybinding exits Poise (`exit`); the emergency chord Ctrl+Alt+Shift+Escape \
             still works"
                .to_string(),
        );
    }
    for cmd in config
        .startup_exec
        .iter()
        .chain(&config.startup_exec_always)
        .chain(&config.keep_ready)
    {
        if let Some(bin) = first_word(cmd)
            && !on_path(bin)
        {
            report
                .warnings
                .push(format!("startup command `{cmd}`: `{bin}` is not on PATH"));
        }
    }
    let mut seen = std::collections::HashSet::new();
    for out in &config.outputs {
        if !seen.insert(out.name.clone()) {
            report
                .warnings
                .push(format!("output `{}` is configured twice", out.name));
        }
    }
    report
}

/// Load (explicit path or auto-discovered) and check. Prints the report; returns the exit code.
pub fn run(explicit: Option<&Path>) -> i32 {
    let (config, path) = match PoiseConfig::load_auto(explicit) {
        Ok(pair) => pair,
        Err(err) => {
            let path = PoiseConfig::find_auto(explicit);
            println!("error: {}", ConfigWarning::of_error(path.as_deref(), &err));
            return 1;
        }
    };
    let report = check(&config, path);
    match &report.path {
        Some(p) => println!("config: {}", p.display()),
        None => println!("config: none found, using built-in defaults"),
    }
    println!(
        "keybindings: {}  outputs: {}  window rules: {}  startup commands: {}",
        config.custom_keybindings.len() + config.mouse_bindings.len(),
        config.outputs.len(),
        config.window_rules.len(),
        config.startup_exec.len() + config.startup_exec_always.len()
    );
    for w in &report.warnings {
        println!("warning: {w}");
    }
    for e in &report.errors {
        println!("error: {e}");
    }
    if report.errors.is_empty() {
        match report.warnings.len() {
            0 => println!("config OK"),
            1 => println!("config OK, with 1 warning"),
            n => println!("config OK, with {n} warnings"),
        }
        0
    } else {
        match report.errors.len() {
            1 => println!("the config has an error"),
            n => println!("the config has {n} errors"),
        }
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_has_no_errors() {
        let report = check(&PoiseConfig::default(), None);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn missing_wallpaper_is_a_warning() {
        let mut cfg = PoiseConfig::default();
        cfg.wallpaper.path = Some(PathBuf::from("/nonexistent/poise-wallpaper.png"));
        let report = check(&cfg, None);
        assert!(report.warnings.iter().any(|w| w.contains("wallpaper")));

        cfg.wallpaper.path = Some(PathBuf::from("#000000"));
        cfg.wallpaper.mode = "solid_color".to_string();
        let report = check(&cfg, None);
        assert!(!report.warnings.iter().any(|w| w.contains("wallpaper")));
    }

    #[test]
    fn negative_gap_is_an_error() {
        let mut cfg = PoiseConfig::default();
        cfg.layout.inner_gap = -1.0;
        assert!(!check(&cfg, None).errors.is_empty());
    }

    #[test]
    fn first_word_skips_env_assignments() {
        assert_eq!(first_word("env FOO=1 foot --server"), Some("foot"));
        assert_eq!(first_word("BAR=2 posture"), Some("posture"));
    }

    #[test]
    fn dropped_settings_are_warnings_and_the_check_still_passes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config");
        std::fs::write(&path, "input type:tablet_tool tool_mode pen relative\n").unwrap();
        let config = PoiseConfig::load_file(&path).unwrap();
        let report = check(&config, Some(path.clone()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("config:1: input type:tablet_tool tool_mode: ")),
            "{:?}",
            report.warnings
        );
        // dev/run-tty.sh and poise-session refuse the config on any other code.
        assert_eq!(run(Some(&path)), 0);
    }

    #[test]
    fn unparsable_file_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("config.toml");
        std::fs::write(&p, "this = = not toml").unwrap();
        assert_eq!(run(Some(&p)), 1);
    }
}
