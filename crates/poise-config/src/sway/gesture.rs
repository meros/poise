//! `bindgesture` and `unbindgesture`: sway's lines, which run a command when the fingers lift, and
//! Poise's `poise_follow`, which follows them.

use std::path::{Path, PathBuf};

use poise_input::{GestureDirection, GestureKind, parse_gesture_spec};
use poise_wm::ParseCommandError;

use super::Refused;
use super::binding::command_to_action;
use crate::bindings::{GestureBinding, InputAction};
use crate::swipes::{Axis, Follow, SwipeFollow};

const FOLLOW: &str = "poise_follow";

/// The gesture that a line is about.
enum Spec {
    /// As in sway.
    Sway(GestureKind, Option<u32>, Vec<GestureDirection>),
    /// `swipe:<fingers>:horizontal` or `:vertical`, for what follows the fingers.
    Along(u32, Axis),
}

fn parse_spec(spec: &str) -> Result<Spec, Refused> {
    let lower = spec.to_ascii_lowercase();
    let axis = |word: &str| {
        [Axis::Horizontal, Axis::Vertical]
            .into_iter()
            .find(|a| a.as_str() == word)
    };
    let parts: Vec<&str> = lower.split(':').collect();
    if !parts.iter().any(|part| axis(part).is_some()) {
        return parse_gesture_spec(spec)
            .map(|(kind, fingers, directions)| Spec::Sway(kind, fingers, directions))
            .ok_or_else(|| Refused::Wrong(format!("no such gesture: `{spec}`")));
    }
    let along = match parts[..] {
        ["swipe", a, b] => match (a.parse(), axis(b), axis(a), b.parse()) {
            (Ok(n), Some(axis), _, _) | (_, _, Some(axis), Ok(n)) => Some((n, axis)),
            _ => None,
        },
        _ => None,
    };
    match along {
        Some((fingers, axis)) if (1..=10).contains(&fingers) => Ok(Spec::Along(fingers, axis)),
        _ => Err(Refused::Wrong(format!(
            "no such gesture: `{spec}`: expected `swipe:<fingers>:horizontal` or \
             `swipe:<fingers>:vertical`"
        ))),
    }
}

/// The flags of a line without its first word, and what comes after them.
fn split_flags(mut rest: &str) -> (Vec<&str>, &str) {
    let mut flags = Vec::new();
    rest = rest.trim();
    while rest.starts_with("--") {
        let (flag, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        flags.push(flag);
        rest = tail.trim_start();
    }
    (flags, rest)
}

/// The command of a `bindgesture` line.
pub(super) fn command_of(line: &str) -> &str {
    let (_, rest) = split_flags(line.strip_prefix("bindgesture").unwrap_or_default());
    let (_, command) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    command.trim()
}

/// What `poise_follow` is to follow a swipe along `axis` with.
fn parse_follow(what: &str, fingers: u32, axis: Axis) -> Result<Vec<Follow>, Refused> {
    let mut found = Vec::new();
    for word in what.split_whitespace() {
        let Some(follow) = Follow::ALL.into_iter().find(|f| f.as_str() == word) else {
            return Err(Refused::Wrong(format!(
                "`{FOLLOW} {word}`: expected `workspace`, `overview` or `strip`"
            )));
        };
        if follow.axis() != axis {
            return Err(Refused::Wrong(format!(
                "`{word}` cannot follow a {} swipe: write `bindgesture swipe:{fingers}:{} \
                 {FOLLOW} {word}`",
                axis.as_str(),
                follow.axis().as_str(),
            )));
        }
        if !found.contains(&follow) {
            found.push(follow);
        }
    }
    if found.is_empty() {
        return Err(Refused::Wrong(format!(
            "`{FOLLOW}` needs what follows the fingers: `workspace`, `overview` or `strip`"
        )));
    }
    Ok(found)
}

/// Where a line is.
type Place = (Option<PathBuf>, usize);

/// The gestures of a config, line by line.
#[derive(Default)]
pub(super) struct GestureLines {
    bindings: Vec<(GestureBinding, Place)>,
    follows: Vec<(SwipeFollow, Place)>,
}

impl GestureLines {
    pub(super) fn finish(self) -> (Vec<GestureBinding>, Vec<SwipeFollow>) {
        (
            self.bindings.into_iter().map(|(b, _)| b).collect(),
            self.follows.into_iter().map(|(f, _)| f).collect(),
        )
    }

    /// `bindgesture [flags] <type>[:<fingers>][:<directions>] <command>`, or
    /// `bindgesture swipe:<fingers>:<horizontal|vertical> poise_follow <what>...`.
    ///
    /// Of two lines for one gesture the later one counts. That is an error when one of them
    /// follows the fingers, and a warning when both are sway's, as in sway.
    pub(super) fn bind(
        &mut self,
        line: &str,
        file: Option<&Path>,
        line_no: usize,
    ) -> Result<(), Refused> {
        let form = || Refused::Wrong(format!("expected `[flags] <gesture> <command>`: {line}"));
        let rest = line.strip_prefix("bindgesture").ok_or_else(form)?;
        if !rest.starts_with(char::is_whitespace) {
            return Err(form());
        }
        let (flags, rest) = split_flags(rest);
        let (name, command) = rest.split_once(char::is_whitespace).ok_or_else(form)?;
        let command = command.trim();
        let follow = command
            .strip_prefix(FOLLOW)
            .filter(|what| what.is_empty() || what.starts_with(char::is_whitespace));
        let place = (file.map(Path::to_path_buf), line_no);

        match (parse_spec(name)?, follow) {
            (Spec::Along(fingers, axis), Some(what)) => {
                let follow = parse_follow(what, fingers, axis)?;
                let earlier = self
                    .take_follow(fingers, axis)
                    .or_else(|| self.take_along(fingers, axis));
                let swipe = SwipeFollow {
                    fingers,
                    axis,
                    follow,
                };
                self.follows.push((swipe, place));
                earlier.map_or(Ok(()), |at| Err(twice(name, &at, file, Refused::Wrong)))
            }
            (Spec::Along(_, axis), None) => {
                let (one, other) = match axis {
                    Axis::Horizontal => ("left", "right"),
                    Axis::Vertical => ("up", "down"),
                };
                Err(Refused::Wrong(format!(
                    "`{}` is only for `{FOLLOW}`: a command runs on `{one}` or `{other}`",
                    axis.as_str()
                )))
            }
            (Spec::Sway(..), Some(_)) => Err(Refused::Wrong(format!(
                "`{FOLLOW}` goes both ways: write `swipe:<fingers>:horizontal` or \
                 `swipe:<fingers>:vertical`, not `{name}`"
            ))),
            (Spec::Sway(kind, fingers, directions), None) => {
                let action = command_to_action(command)?;
                if matches!(
                    action,
                    InputAction::ApproveRequest | InputAction::RejectRequest
                ) {
                    return Err(ParseCommandError::KeyOnly(command.to_string()).into());
                }
                let binding = GestureBinding {
                    kind,
                    fingers,
                    directions,
                    exact: flags.contains(&"--exact"),
                    raw_command: command.to_string(),
                    action,
                };
                let follow = along(&binding).and_then(|(n, axis)| self.take_follow(n, axis));
                let same = self.take_same(&binding);
                self.bindings.push((binding, place));
                match (follow, same) {
                    (Some(at), _) => Err(twice(name, &at, file, Refused::Wrong)),
                    (None, Some(at)) if !flags.contains(&"--no-warn") => {
                        Err(twice(name, &at, file, Refused::Without))
                    }
                    _ => Ok(()),
                }
            }
        }
    }

    /// `unbindgesture [--exact] <gesture>`: as in sway, and for Poise's own swipes, which then go
    /// to the app.
    pub(super) fn unbind(
        &mut self,
        line: &str,
        file: Option<&Path>,
        line_no: usize,
    ) -> Result<(), Refused> {
        let rest = line.strip_prefix("unbindgesture").unwrap_or_default();
        let (flags, name) = split_flags(rest);
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(Refused::Wrong(format!(
                "expected `[flags] <gesture>`: {line}"
            )));
        }
        match parse_spec(name)? {
            Spec::Along(fingers, axis) => {
                self.take_follow(fingers, axis);
                let none = SwipeFollow {
                    fingers,
                    axis,
                    follow: Vec::new(),
                };
                let place = (file.map(Path::to_path_buf), line_no);
                self.follows.push((none, place));
                Ok(())
            }
            Spec::Sway(kind, fingers, directions) => {
                let exact = flags.contains(&"--exact");
                let before = self.bindings.len();
                self.bindings.retain(|(b, _)| {
                    (b.kind, b.fingers, &b.directions, b.exact)
                        != (kind, fingers, &directions, exact)
                });
                if self.bindings.len() < before {
                    return Ok(());
                }
                Err(Refused::Wrong(format!(
                    "no line before this one binds `{name}`"
                )))
            }
        }
    }

    /// Take away what follows this swipe. Where its line is, unless that was an `unbindgesture`.
    fn take_follow(&mut self, fingers: u32, axis: Axis) -> Option<Place> {
        let mut lines = self.follows.iter();
        let at = lines.position(|(f, _)| f.fingers == fingers && f.axis == axis)?;
        let (old, place) = self.follows.remove(at);
        (!old.follow.is_empty()).then_some(place)
    }

    /// Take away the commands that run on this swipe only. Where the last of them is.
    fn take_along(&mut self, fingers: u32, axis: Axis) -> Option<Place> {
        let (gone, stay) = std::mem::take(&mut self.bindings)
            .into_iter()
            .partition(|(b, _)| along(b) == Some((fingers, axis)));
        self.bindings = stay;
        gone.into_iter().next_back().map(|(_, place)| place)
    }

    fn take_same(&mut self, new: &GestureBinding) -> Option<Place> {
        let at = self.bindings.iter().position(|(b, _)| {
            (b.kind, b.fingers, &b.directions, b.exact)
                == (new.kind, new.fingers, &new.directions, new.exact)
        })?;
        Some(self.bindings.remove(at).1)
    }
}

/// The one swipe that a binding runs on: so many fingers along one axis. None for a line about
/// more than that, which is less specific than one that follows the fingers and stays beside it.
fn along(binding: &GestureBinding) -> Option<(u32, Axis)> {
    if binding.kind != GestureKind::Swipe || binding.directions.is_empty() {
        return None;
    }
    let fingers = binding.fingers?;
    [Axis::Horizontal, Axis::Vertical]
        .into_iter()
        .find(|axis| binding.directions.iter().all(|d| axis.has(*d)))
        .map(|axis| (fingers, axis))
}

fn twice(name: &str, at: &Place, file: Option<&Path>, how: fn(String) -> Refused) -> Refused {
    let (other, line) = at;
    let place = match other {
        Some(other) if Some(other.as_path()) != file => format!("{}:{line}", other.display()),
        _ => format!("line {line}"),
    };
    how(format!(
        "{place} binds this gesture too: only this line, `{name}`, counts"
    ))
}
