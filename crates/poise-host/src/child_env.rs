//! Keep Poise's own library environment out of the processes it launches.
//!
//! The Nix package wraps `poise` with `LD_LIBRARY_PATH` pointing at its Mesa/libdrm/wayland
//! closure, and the dev shell sets `LD_LIBRARY_PATH` plus `__EGL_VENDOR_LIBRARY_FILENAMES`.
//! `nix/system-gl.sh`, `dev/run-tty.sh` and `dev/run-vkms.sh` set those, `GBM_BACKENDS_PATH`,
//! `LIBGL_DRIVERS_PATH`, `VK_DRIVER_FILES` and `VK_ADD_DRIVER_FILES`.
//! Children that inherit those load Poise's Mesa instead of their own: Xwayland 24.1 segfaults at
//! startup, and browsers, mpv or games can pick up a mismatched libGL.
//!
//! Whoever injects the variables records the value they had before in `POISE_ORIG_<VAR>`:
//!
//! * empty: the variable was unset, so children get it removed;
//! * `=<value>`: it was set to `<value>`, so children get that back.
//!
//! When there is no marker (e.g. an unwrapped `cargo run` outside the dev shell), the variable
//! was the user's own and is passed through unchanged. Children never see the markers.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::process::Command;

/// Variables Poise's wrapper, dev shell or launch scripts may inject for its own GPU stack.
/// `dev/mark-gl-env.sh` holds the same list.
pub const SANITIZED_VARS: &[&str] = &[
    "LD_LIBRARY_PATH",
    "__EGL_VENDOR_LIBRARY_FILENAMES",
    "GBM_BACKENDS_PATH",
    "LIBGL_DRIVERS_PATH",
    "VK_DRIVER_FILES",
    "VK_ADD_DRIVER_FILES",
    // Set by Poise itself (`poise_backend::driver_env`).
    "ANV_DEBUG",
];

/// Prefix of the variables that remember a sanitized variable's pre-injection value.
pub const ORIG_PREFIX: &str = "POISE_ORIG_";

/// What a child's environment does with one variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvChange {
    Set(String, OsString),
    Remove(String),
}

/// The changes that give a child the environment Poise was started with, from `lookup` (the
/// process environment in production).
pub fn child_env_changes(lookup: impl Fn(&str) -> Option<OsString>) -> Vec<EnvChange> {
    let mut changes = Vec::new();
    for var in SANITIZED_VARS {
        let marker = format!("{ORIG_PREFIX}{var}");
        let Some(orig) = lookup(&marker) else {
            continue;
        };
        changes.push(EnvChange::Remove(marker));
        match orig.as_bytes().strip_prefix(b"=") {
            Some(value) => changes.push(EnvChange::Set(
                (*var).to_string(),
                OsStr::from_bytes(value).to_os_string(),
            )),
            None => changes.push(EnvChange::Remove((*var).to_string())),
        }
    }
    changes
}

/// Restore the pre-wrap values of [`SANITIZED_VARS`] on `cmd` (see module docs).
pub fn sanitize_child_env(cmd: &mut Command) {
    apply_changes(cmd, child_env_changes(|k| std::env::var_os(k)));
}

fn apply_changes(cmd: &mut Command, changes: Vec<EnvChange>) {
    for change in changes {
        match change {
            EnvChange::Set(k, v) => cmd.env(k, v),
            EnvChange::Remove(k) => cmd.env_remove(k),
        };
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn changes(env: &[(&str, &str)]) -> Vec<EnvChange> {
        let map: HashMap<String, OsString> = env
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect();
        child_env_changes(|k| map.get(k).cloned())
    }

    #[test]
    fn no_markers_leaves_user_env_alone() {
        assert!(changes(&[("LD_LIBRARY_PATH", "/opt/mine")]).is_empty());
    }

    #[test]
    fn empty_marker_removes_injected_var() {
        assert_eq!(
            changes(&[
                ("LD_LIBRARY_PATH", "/nix/store/mesa/lib"),
                ("POISE_ORIG_LD_LIBRARY_PATH", ""),
            ]),
            vec![
                EnvChange::Remove("POISE_ORIG_LD_LIBRARY_PATH".into()),
                EnvChange::Remove("LD_LIBRARY_PATH".into()),
            ]
        );
    }

    #[test]
    fn value_marker_restores_original() {
        assert_eq!(
            changes(&[
                ("LD_LIBRARY_PATH", "/nix/store/mesa/lib:/opt/mine"),
                ("POISE_ORIG_LD_LIBRARY_PATH", "=/opt/mine"),
                ("POISE_ORIG___EGL_VENDOR_LIBRARY_FILENAMES", "="),
            ]),
            vec![
                EnvChange::Remove("POISE_ORIG_LD_LIBRARY_PATH".into()),
                EnvChange::Set("LD_LIBRARY_PATH".into(), "/opt/mine".into()),
                EnvChange::Remove("POISE_ORIG___EGL_VENDOR_LIBRARY_FILENAMES".into()),
                EnvChange::Set("__EGL_VENDOR_LIBRARY_FILENAMES".into(), "".into()),
            ]
        );
    }

    #[test]
    fn command_gets_changes_applied() {
        let mut cmd = Command::new("true");
        apply_changes(
            &mut cmd,
            changes(&[
                ("POISE_ORIG_LD_LIBRARY_PATH", ""),
                (
                    "POISE_ORIG___EGL_VENDOR_LIBRARY_FILENAMES",
                    "=/etc/egl.json",
                ),
            ]),
        );
        let envs: HashMap<_, _> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert_eq!(envs[OsStr::new("LD_LIBRARY_PATH")], None);
        assert_eq!(
            envs[OsStr::new("__EGL_VENDOR_LIBRARY_FILENAMES")],
            Some("/etc/egl.json".into())
        );
        assert_eq!(envs[OsStr::new("POISE_ORIG_LD_LIBRARY_PATH")], None);
    }
}
