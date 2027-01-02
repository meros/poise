//! When `auto` must not take Vulkan: the user's file says so, or the last starts with it went badly.
//!
//! A Vulkan that reports an error is replaced by software in the same process ([`crate::recovery`]). A
//! driver that crashes or hangs takes Poise with it, and at the login nobody could then choose
//! another renderer: the next start would do the same again. So a session on real screens notes on
//! disk that `auto` runs Vulkan, that a picture came, and that it ended as it should. The next
//! start reads the note ([`Guard`]).
//!
//! `POISE_VULKAN_FAIL=crash|hang|crash-late` plays such a driver, for tests: it ends the process,
//! blocks it, or ends it a while after the first picture. Only a session with a [`Guard`] does so,
//! before a device is looked for, so it works on a computer without a GPU.
//!
//! Only `auto` asks here. A chosen `--renderer vulkan` is tried every time.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::warn;

/// While this file is in Poise's config folder, `auto` is software.
pub const NO_VULKAN: &str = "no-vulkan";

/// Two sessions that end unexpectedly within this time are not a coincidence.
const BAD_ENDS_WITHIN: Duration = Duration::from_secs(600);

/// With `POISE_VULKAN_FAIL=crash-late` Poise lives this long after its first picture.
const LATE_CRASH: Duration = Duration::from_secs(3);

/// What `POISE_VULKAN_FAIL` plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Played {
    Crash,
    Hang,
    CrashLate,
}

fn played() -> Option<Played> {
    match std::env::var(crate::renderer::FAIL_VARIABLE).ok()?.as_str() {
        "crash" => Some(Played::Crash),
        "hang" => Some(Played::Hang),
        "crash-late" => Some(Played::CrashLate),
        _ => None,
    }
}

/// Why the user's own file keeps `auto` from Vulkan. Read at every start.
#[must_use]
pub fn forbidden_by_file() -> Option<String> {
    let dir = config_dir(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )?;
    forbidden_in(&dir)
}

fn config_dir(
    xdg: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    xdg.filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(home.filter(|h| !h.is_empty())?).join(".config")))
        .map(|dir| dir.join("poise"))
}

fn forbidden_in(dir: &Path) -> Option<String> {
    let file = dir.join(NO_VULKAN);
    // A link that leads nowhere counts too: someone put it there.
    file.symlink_metadata()
        .is_ok()
        .then(|| format!("{} exists", file.display()))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Note {
    /// The boot and the program that the rest is about.
    boot: String,
    build: String,
    /// Vulkan runs, or ran when Poise ended without a word. True once a picture was drawn.
    running: Option<bool>,
    /// When the starts were, in Unix seconds, that found the one before ended badly.
    bad_ends: Vec<u64>,
    /// `auto` is software for the rest of this boot and build.
    refused: Option<String>,
}

impl Note {
    /// A start with `auto`. `Err` says why it must be software.
    fn start(&mut self, boot: &str, build: &str, now: u64) -> Result<(), String> {
        let last = self.running.take();
        if self.build != build || self.boot != boot {
            // What a power cut ended says nothing, but a start that never drew may have frozen
            // the computer.
            let same_build = self.build == build;
            *self = Self {
                boot: boot.to_string(),
                build: build.to_string(),
                running: None,
                bad_ends: Vec::new(),
                refused: None,
            };
            if !(same_build && last == Some(false)) {
                self.running = Some(false);
                return Ok(());
            }
        }
        match last {
            Some(false) => {
                self.refused = Some("the last start with Vulkan drew no picture".to_string());
            }
            Some(true) => {
                self.bad_ends.push(now);
                let since = now.saturating_sub(BAD_ENDS_WITHIN.as_secs());
                self.bad_ends.retain(|t| (since..=now).contains(t));
                if self.bad_ends.len() >= 2 {
                    self.refused = Some(format!(
                        "Poise ended unexpectedly twice within {} minutes with Vulkan",
                        BAD_ENDS_WITHIN.as_secs() / 60
                    ));
                }
            }
            None => {}
        }
        match &self.refused {
            Some(why) => Err(format!(
                "{why}; Vulkan is tried again after the next boot or upgrade"
            )),
            None => {
                self.running = Some(false);
                Ok(())
            }
        }
    }
}

/// The note of one seat.
#[derive(Debug)]
pub(crate) struct Guard {
    path: PathBuf,
    note: Note,
}

impl Guard {
    /// Before Vulkan is touched. `Err` says why `auto` must be software. With `cold` nothing was on the
    /// screen before: then the note is on the disk before this returns, as the driver may freeze
    /// the computer.
    pub(crate) fn start(state_dir: &Path, seat: &str, cold: bool) -> Result<Self, String> {
        let seat: String = seat
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let path = state_dir.join(format!("vulkan-{seat}.json"));
        let mut note: Note = std::fs::read(&path)
            .ok()
            .and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_default();
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
        let build = std::env::current_exe().unwrap_or_default();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let answer = note.start(boot.trim(), &build.to_string_lossy(), now);
        let guard = Self { path, note };
        guard.write(cold);
        answer?;
        match played() {
            Some(Played::Crash) => std::process::abort(),
            Some(Played::Hang) => loop {
                std::thread::sleep(Duration::from_secs(3600));
            },
            Some(Played::CrashLate) | None => Ok(guard),
        }
    }

    /// A picture was drawn.
    pub(crate) fn drew(&mut self) {
        if self.note.running == Some(false) {
            self.note.running = Some(true);
            self.write(false);
            if played() == Some(Played::CrashLate) {
                std::thread::spawn(|| {
                    std::thread::sleep(LATE_CRASH);
                    std::process::abort();
                });
            }
        }
    }

    /// Something else draws in place of the card's Vulkan.
    pub(crate) fn not_used(self) -> Option<Self> {
        if played() == Some(Played::CrashLate) {
            // Without a GPU too this must be a session that Vulkan ends.
            return Some(self);
        }
        self.ended();
        None
    }

    /// Vulkan is not in use any more: Poise ends as it should, or software has taken over.
    pub(crate) fn ended(mut self) {
        self.note.running = None;
        self.write(false);
    }

    fn write(&self, to_disk: bool) {
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let new = self.path.with_extension("new");
            let mut file = std::fs::File::create(&new)?;
            file.write_all(&serde_json::to_vec(&self.note)?)?;
            if to_disk {
                file.sync_data()?;
            }
            std::fs::rename(&new, &self.path)
        };
        if let Err(err) = write() {
            warn!(path = %self.path.display(), "cannot note how Vulkan runs: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn started() -> Note {
        let mut note = Note::default();
        assert_eq!(note.start("boot", "build", NOW), Ok(()));
        note
    }

    #[test]
    fn a_session_that_ended_well_leaves_vulkan_alone() {
        let mut note = started();
        for i in 1..20 {
            note.running = None;
            assert_eq!(note.start("boot", "build", NOW + i), Ok(()));
        }
    }

    #[test]
    fn a_start_without_a_picture_is_not_tried_again() {
        let mut note = started();
        assert!(note.start("boot", "build", NOW + 5).is_err());
        // Nor after that: software ran and ended well.
        assert!(note.start("boot", "build", NOW + 9000).is_err());
        // An upgrade may have mended it.
        assert_eq!(note.start("boot", "new build", NOW + 9001), Ok(()));
    }

    #[test]
    fn a_start_that_froze_the_computer_is_not_tried_at_the_next_boot() {
        let mut note = started();
        assert!(note.start("boot 2", "build", NOW + 90).is_err());
        assert_eq!(note.start("boot 3", "build", NOW + 900), Ok(()));
    }

    #[test]
    fn one_crash_keeps_vulkan_and_a_second_soon_after_does_not() {
        let mut note = started();
        note.running = Some(true);
        assert_eq!(note.start("boot", "build", NOW + 1000), Ok(()));
        note.running = Some(true);
        assert_eq!(note.start("boot", "build", NOW + 1601), Ok(()));
        note.running = Some(true);
        let why = note.start("boot", "build", NOW + 1700).unwrap_err();
        assert!(why.contains("twice"), "{why}");
        // A power cut or a new boot starts afresh.
        assert_eq!(note.start("boot 2", "build", NOW + 1800), Ok(()));
        note.running = Some(true);
        assert_eq!(note.start("boot 3", "build", NOW + 1900), Ok(()));
        assert!(note.bad_ends.is_empty());
    }

    #[test]
    fn the_note_outlives_the_process() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = Guard::start(dir.path(), "seat0", true).unwrap();
        first.drew();
        first.ended();
        // This one says nothing more: it crashed before its first picture.
        let _ = Guard::start(dir.path(), "seat0", false).unwrap();
        assert!(Guard::start(dir.path(), "seat0", false).is_err());
        // Another seat is another session.
        assert!(Guard::start(dir.path(), "seat-vkms", false).is_ok());
        // A note that cannot be read is no reason against Vulkan.
        std::fs::write(dir.path().join("vulkan-seat0.json"), "{").unwrap();
        assert!(Guard::start(dir.path(), "seat0", false).is_ok());
    }

    #[test]
    fn the_file_is_looked_for_in_poises_config_folder() {
        let os = |s: &str| Some(std::ffi::OsString::from(s));
        assert_eq!(config_dir(os("/x"), os("/h")), Some("/x/poise".into()));
        assert_eq!(
            config_dir(os(""), os("/h")),
            Some("/h/.config/poise".into())
        );
        assert_eq!(config_dir(None, None), None);
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(forbidden_in(dir.path()), None);
        std::fs::write(dir.path().join(NO_VULKAN), "").unwrap();
        assert!(forbidden_in(dir.path()).unwrap().contains(NO_VULKAN));
    }
}
