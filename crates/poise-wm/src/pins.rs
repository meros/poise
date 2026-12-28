//! Pins: small live pictures of a workspace, or of a part of a window, that stay in sight over
//! whatever the screen shows (`docs/PINS.md`). This is which ones there are, where the user put
//! them, and the command `poise_pin`; the shell draws them.
//!
//! A pin goes with its workspace or its window. Undo does not touch pins: they are not a part of
//! the layout.

use poise_types::PinCorner;
use serde::{Deserialize, Serialize};

use crate::command::{CommandError, WmCommand};
use crate::homes::OutputRef;
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::state::{WmEvent, WmState};
use crate::tree::Workspace;

/// `on`, `off` or the other of what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PinChange {
    On,
    Off,
    Toggle,
}

impl PinChange {
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "on" => Some(Self::On),
            "off" => Some(Self::Off),
            "toggle" => Some(Self::Toggle),
            _ => None,
        }
    }

    const fn of(self, now: bool) -> bool {
        match self {
            Self::On => true,
            Self::Off => false,
            Self::Toggle => !now,
        }
    }
}

/// `poise_pin ...`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinCommand {
    /// `[on|off|toggle] [<workspace>]`; `None` is the focused one.
    Workspace {
        name: Option<String>,
        change: PinChange,
    },
    /// `region <x> <y> <w> <h>`: this part of the window with the focus, or of the one that
    /// criteria select, as fractions of its size.
    Region { crop: [f32; 4] },
    /// `remove <key>`.
    Remove(u64),
    /// `go <key>`: to the workspace, or the window.
    Go(u64),
    /// `follow <key>`: with the others again, after it was moved by hand.
    Follow(u64),
    /// `tuck on|off|toggle`: all of them out of sight, and none is unpinned.
    Tuck(PinChange),
    /// The user dragged it there. No text command says this.
    Place { key: u64, place: PinPlace },
}

/// What a pin shows.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinShows {
    Workspace(WorkspaceId),
    /// A part of a window, as fractions of its size: left, top, width, height.
    Region {
        window: WindowId,
        crop: [f32; 4],
    },
}

/// Where the user put a pin: on this screen, this far from the edges at the corner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PinPlace {
    pub output: OutputRef,
    pub corner: PinCorner,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pin {
    /// Its name in commands. Never used again for another one.
    pub key: u64,
    pub shows: PinShows,
    /// `None`: with the others, on the screen with the focus.
    #[serde(default)]
    pub place: Option<PinPlace>,
}

/// All pins, the oldest first.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pins {
    pub(crate) list: Vec<Pin>,
    pub(crate) tucked: bool,
    next_key: u64,
    /// What the last event said, to tell what a change of the tree did to them.
    #[serde(skip)]
    told: Vec<PinInfo>,
}

impl Pins {
    #[must_use]
    pub fn list(&self) -> &[Pin] {
        &self.list
    }

    #[must_use]
    pub fn get(&self, key: u64) -> Option<&Pin> {
        self.list.iter().find(|p| p.key == key)
    }

    /// Whether they are all out of sight.
    #[must_use]
    pub const fn tucked(&self) -> bool {
        self.tucked
    }

    /// The outputs that pins wait for, or are on.
    pub(crate) fn outputs_mut(&mut self) -> impl Iterator<Item = &mut OutputRef> {
        (self.list.iter_mut()).filter_map(|p| Some(&mut p.place.as_mut()?.output))
    }
}

/// A pin as IPC tells it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PinInfo {
    pub key: u64,
    /// The name of its workspace: for a region, the one its window is on.
    pub workspace: String,
    pub label: String,
    /// Whether the user put it where it is.
    pub fixed: bool,
    /// The part of a window that it shows.
    pub region: Option<PinRegion>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PinRegion {
    pub con_id: u64,
    pub app_id: String,
    /// Left, top, width and height, as fractions of the window.
    pub crop: [f32; 4],
}

/// Why the pins are not as they were.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinEvent {
    Pinned,
    /// By a command or a click.
    Unpinned,
    /// Its workspace or window is gone.
    Gone,
    Moved,
    Tucked,
    Untucked,
    /// Another name, or a window on another workspace.
    Update,
}

impl PinEvent {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Unpinned => "unpinned",
            Self::Gone => "gone",
            Self::Moved => "moved",
            Self::Tucked => "tucked",
            Self::Untucked => "untucked",
            Self::Update => "update",
        }
    }
}

/// What a person calls a workspace: the title it was given, else its name without the number, else
/// the number.
#[must_use]
pub fn workspace_label(title: Option<&str>, name: &str, num: Option<i32>) -> String {
    if let Some(title) = title {
        return title.to_string();
    }
    let Some(num) = num else {
        return name.to_string();
    };
    let num = num.to_string();
    let rest = name.strip_prefix(&num).unwrap_or(name);
    let rest = rest.trim_start_matches([':', ' ']);
    if rest.is_empty() {
        num
    } else {
        rest.to_string()
    }
}

/// "firefox" for "org.mozilla.firefox".
fn app_label(app_id: &str) -> &str {
    let last = app_id.rsplit('.').next().unwrap_or(app_id);
    if last.is_empty() { app_id } else { last }
}

fn label_of(ws: &Workspace) -> String {
    workspace_label(ws.title.as_deref(), &ws.name, ws.num)
}

impl WmState {
    #[must_use]
    pub fn is_workspace_pinned(&self, ws: WorkspaceId) -> bool {
        self.pins.list.iter().any(|p| shows_workspace(p, ws))
    }

    /// The workspace that a pin is about: for a region, the one its window is on.
    #[must_use]
    pub fn pin_workspace(&self, pin: &Pin) -> Option<WorkspaceId> {
        match pin.shows {
            PinShows::Workspace(ws) => Some(ws),
            PinShows::Region { window, .. } => self.window_workspace(window),
        }
    }

    /// Whether what the pin shows is on a screen anyway.
    #[must_use]
    pub fn pin_is_at_home(&self, pin: &Pin) -> bool {
        if let PinShows::Region { window, .. } = pin.shows
            && let Some(&id) = self.window_to_node.get(&window)
            && self.is_scratchpad_hidden(id)
        {
            return false;
        }
        (self.pin_workspace(pin)).is_some_and(|ws| self.is_workspace_shown(ws))
    }

    /// The screen that the user put it on, while that is there.
    #[must_use]
    pub fn pin_output(&self, pin: &Pin) -> Option<OutputId> {
        let place = pin.place.as_ref()?;
        let there = || self.outputs.values().map(|o| (o.id, o.output_ref()));
        (there().find(|(_, o)| *o == place.output))
            .or_else(|| there().find(|(_, o)| o.may_be(&place.output)))
            .map(|(id, _)| id)
    }

    #[must_use]
    pub fn pin_info(&self, pin: &Pin) -> Option<PinInfo> {
        let ws = self.workspaces.get(&self.pin_workspace(pin)?)?;
        let label = label_of(ws);
        let (label, region) = match pin.shows {
            PinShows::Workspace(_) => (label, None),
            PinShows::Region { window, crop } => {
                let id = *self.window_to_node.get(&window)?;
                let meta = self.containers.get(&id)?.as_leaf()?;
                let region = PinRegion {
                    con_id: id.raw(),
                    app_id: meta.app_id.clone(),
                    crop,
                };
                let app = app_label(&meta.app_id);
                (format!("{app} · {label}"), Some(region))
            }
        };
        Some(PinInfo {
            key: pin.key,
            workspace: ws.name.clone(),
            label,
            fixed: pin.place.is_some(),
            region,
        })
    }

    #[must_use]
    pub fn pin_infos(&self) -> Vec<PinInfo> {
        (self.pins.list.iter())
            .filter_map(|p| self.pin_info(p))
            .collect()
    }

    /// `poise_pin`.
    pub(crate) fn run_pin_command(
        &mut self,
        cmd: PinCommand,
        selected: Option<NodeId>,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        match cmd {
            PinCommand::Workspace { name, change } => {
                let ws = match &name {
                    Some(name) => self.find_workspace_by_name(name).ok_or_else(|| {
                        CommandError::failed(format!("No workspace is named '{name}'"))
                    })?,
                    None => (selected.and_then(|id| self.workspace_of(id)))
                        .or_else(|| self.active_workspace_id())
                        .ok_or_else(|| CommandError::failed("No workspace is focused"))?,
                };
                let now = self.pins.list.iter().find(|p| shows_workspace(p, ws));
                match (now.map(|p| p.key), change.of(now.is_some())) {
                    (None, true) => self.add_pin(PinShows::Workspace(ws), events),
                    (Some(key), false) => self.remove_pin(key, events)?,
                    _ => {}
                }
            }
            PinCommand::Region { crop } => {
                let window = match selected {
                    Some(id) => (self.containers.get(&id)).and_then(|c| Some(c.as_leaf()?.window)),
                    None => self.focused_window(),
                };
                let window =
                    window.ok_or_else(|| CommandError::failed("There is no window to pin"))?;
                // One region of a window: a new one takes the place of the last.
                let last = self.pins.list.iter_mut().find(
                    |p| matches!(p.shows, PinShows::Region { window: of, .. } if of == window),
                );
                let shows = PinShows::Region { window, crop };
                if let Some(pin) = last {
                    pin.shows = shows;
                    let key = pin.key;
                    self.tell_pins(PinEvent::Pinned, Some(key), events);
                } else {
                    self.add_pin(shows, events);
                }
            }
            PinCommand::Remove(key) => self.remove_pin(key, events)?,
            PinCommand::Go(key) => match self.known_pin(key)?.shows {
                PinShows::Workspace(ws) => self.focus_workspace_by_id(ws, events),
                PinShows::Region { window, .. } => {
                    let id = self.window_to_node.get(&window).copied();
                    self.run_command(WmCommand::Focus, id, events)?;
                }
            },
            PinCommand::Follow(key) => self.put_pin(key, None, events)?,
            PinCommand::Place { key, place } => self.put_pin(key, Some(place), events)?,
            PinCommand::Tuck(change) => {
                let tucked = change.of(self.pins.tucked);
                if tucked != self.pins.tucked {
                    self.pins.tucked = tucked;
                    let what = if tucked {
                        PinEvent::Tucked
                    } else {
                        PinEvent::Untucked
                    };
                    self.tell_pins(what, None, events);
                }
            }
        }
        Ok(())
    }

    fn known_pin(&self, key: u64) -> Result<&Pin, CommandError> {
        (self.pins.get(key)).ok_or_else(|| CommandError::failed(format!("There is no pin {key}")))
    }

    fn add_pin(&mut self, shows: PinShows, events: &mut Vec<WmEvent>) {
        self.pins.next_key += 1;
        let key = self.pins.next_key;
        self.pins.list.push(Pin {
            key,
            shows,
            place: None,
        });
        self.tell_pins(PinEvent::Pinned, Some(key), events);
    }

    fn remove_pin(&mut self, key: u64, events: &mut Vec<WmEvent>) -> Result<(), CommandError> {
        let was = self.pin_info(self.known_pin(key)?);
        self.pins.list.retain(|p| p.key != key);
        self.pins.told = self.pin_infos();
        events.push(WmEvent::PinsChanged {
            change: PinEvent::Unpinned,
            pin: was.map(Box::new),
        });
        Ok(())
    }

    fn put_pin(
        &mut self,
        key: u64,
        place: Option<PinPlace>,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        self.known_pin(key)?;
        let pin = self.pins.list.iter_mut().find(|p| p.key == key);
        if let Some(pin) = pin.filter(|p| p.place != place) {
            pin.place = place;
            self.tell_pins(PinEvent::Moved, Some(key), events);
        }
        Ok(())
    }

    fn tell_pins(&mut self, change: PinEvent, key: Option<u64>, events: &mut Vec<WmEvent>) {
        let pin = key.and_then(|key| self.pin_info(self.pins.get(key)?));
        self.pins.told = self.pin_infos();
        events.push(WmEvent::PinsChanged {
            change,
            pin: pin.map(Box::new),
        });
    }

    /// Bring the pins in line with the changed tree.
    pub(crate) fn settle_pins(&mut self, events: &mut Vec<WmEvent>) {
        if self.pins.list.is_empty() && self.pins.told.is_empty() {
            return;
        }
        let mut now = self.pin_infos();
        if now == self.pins.told {
            return;
        }
        // What has nothing to tell has nothing to show.
        (self.pins.list).retain(|p| now.iter().any(|info| info.key == p.key));
        std::mem::swap(&mut now, &mut self.pins.told);
        let (kept, gone): (Vec<_>, Vec<_>) = (now.into_iter())
            .partition(|was| self.pins.told.iter().any(|info| info.key == was.key));
        let updated = kept != self.pins.told;
        for was in gone {
            events.push(WmEvent::PinsChanged {
                change: PinEvent::Gone,
                pin: Some(Box::new(was)),
            });
        }
        if updated {
            events.push(WmEvent::PinsChanged {
                change: PinEvent::Update,
                pin: None,
            });
        }
    }
}

fn shows_workspace(pin: &Pin, ws: WorkspaceId) -> bool {
    pin.shows == PinShows::Workspace(ws)
}

/// The words after `poise_pin`. `None`: they say nothing that it knows.
pub(crate) fn parse_pin(words: &[&str]) -> Option<PinCommand> {
    let key = |word: &str| word.parse().ok();
    Some(match words {
        ["region", rest @ ..] => {
            let numbers: Option<Vec<f32>> = rest
                .iter()
                .map(|w| poise_types::number(w, 0.0, 1.0))
                .collect();
            let [x, y, w, h] = <[f32; 4]>::try_from(numbers?).ok()?;
            let (w, h) = (w.min(1.0 - x), h.min(1.0 - y));
            if w <= 0.0 || h <= 0.0 {
                return None;
            }
            PinCommand::Region { crop: [x, y, w, h] }
        }
        ["remove", word] => PinCommand::Remove(key(word)?),
        ["go", word] => PinCommand::Go(key(word)?),
        ["follow", word] => PinCommand::Follow(key(word)?),
        ["tuck"] => PinCommand::Tuck(PinChange::Toggle),
        ["tuck", word] => PinCommand::Tuck(PinChange::parse(word)?),
        [] => PinCommand::Workspace {
            name: None,
            change: PinChange::Toggle,
        },
        [change, name @ ..] => PinCommand::Workspace {
            change: PinChange::parse(change)?,
            name: (!name.is_empty()).then(|| name.join(" ")),
        },
    })
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;

    use super::*;
    use crate::command::parse_command_list;

    fn desk() -> WmState {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1000.0, 600.0), 1.0);
        wm.open_window("one", "org.example.One");
        wm
    }

    /// Run `line`, which has to work. What it told of the pins.
    fn run(wm: &mut WmState, line: &str) -> Vec<(PinEvent, Option<u64>)> {
        let (events, results) = wm.run_commands(line);
        assert!(results.iter().all(Result::is_ok), "{line}: {results:?}");
        told(events)
    }

    fn told(events: Vec<WmEvent>) -> Vec<(PinEvent, Option<u64>)> {
        let pins = events.into_iter().filter_map(|e| match e {
            WmEvent::PinsChanged { change, pin } => Some((change, pin.map(|p| p.key))),
            _ => None,
        });
        pins.collect()
    }

    fn keys(wm: &WmState) -> Vec<u64> {
        wm.pins.list.iter().map(|p| p.key).collect()
    }

    #[test]
    fn pinning_a_workspace_again_unpins_it() {
        let mut wm = desk();
        let ws = wm.active_workspace_id().unwrap();
        assert_eq!(run(&mut wm, "poise_pin"), [(PinEvent::Pinned, Some(1))]);
        assert!(wm.is_workspace_pinned(ws));
        assert_eq!(run(&mut wm, "poise_pin on 1"), []);
        assert_eq!(
            run(&mut wm, "poise_pin toggle 1"),
            [(PinEvent::Unpinned, Some(1))]
        );
        assert!(!wm.is_workspace_pinned(ws));
        // A key is never used again.
        run(&mut wm, "poise_pin on");
        assert_eq!(keys(&wm), [2]);
        assert!(wm.run_commands("poise_pin on nowhere").1[0].is_err());
        assert!(wm.run_commands("poise_pin remove 9").1[0].is_err());
    }

    #[test]
    fn a_pin_goes_with_its_workspace_or_window() {
        let mut wm = desk();
        run(&mut wm, "workspace 2");
        let (window, _) = wm.open_window("two", "org.example.Two");
        run(&mut wm, "poise_pin; poise_pin region 0.5 0 0.5 1");
        let info = wm.pin_infos();
        assert_eq!(info[0].label, "2");
        assert_eq!(info[1].label, "Two · 2");
        // The window goes elsewhere, and its region with it. Workspace 2 is empty, but in sight.
        assert_eq!(
            run(&mut wm, "move container to workspace 3"),
            [(PinEvent::Update, None)]
        );
        assert_eq!(wm.pin_infos()[1].workspace, "3");
        assert_eq!(run(&mut wm, "workspace 1"), [(PinEvent::Gone, Some(1))]);
        assert_eq!(
            told(wm.close_window(window)),
            [(PinEvent::Gone, Some(2))],
            "the region"
        );
        assert_eq!(keys(&wm), [0; 0]);
    }

    #[test]
    fn a_window_has_one_region() {
        let mut wm = desk();
        run(&mut wm, "poise_pin region 0 0 0.5 0.5");
        run(&mut wm, "[app_id=One] poise_pin region 0.5 0.5 0.9 0.9");
        let crop = [0.5, 0.5, 0.5, 0.5];
        assert_eq!(keys(&wm), [1]);
        assert_eq!(wm.pin_infos()[0].region.as_ref().unwrap().crop, crop);
        for bad in ["0 0 0 1", "1 0 1 1", "0 0 1", "0 0 1 2", "a b c d"] {
            let (_, error) = parse_command_list(&format!("poise_pin region {bad}"));
            assert!(error.is_some(), "{bad}");
        }
    }

    #[test]
    fn go_focuses_what_the_pin_shows() {
        let mut wm = desk();
        let one = wm.focused_window();
        run(&mut wm, "poise_pin region 0 0 1 1; workspace 2");
        wm.open_window("two", "two");
        run(&mut wm, "poise_pin on 2; poise_pin go 1");
        assert_eq!(wm.focused_window(), one);
        run(&mut wm, "poise_pin go 2");
        assert_eq!(wm.focused_window(), wm.window_to_node.keys().max().copied());
    }

    #[test]
    fn undo_keeps_pins_and_tells_what_it_took() {
        let mut wm = desk();
        let run_step = |wm: &mut WmState, line: &str| {
            let (commands, _) = parse_command_list(line);
            wm.apply_transaction(line, commands);
        };
        run_step(&mut wm, "workspace 2");
        wm.open_window("two", "two");
        run_step(&mut wm, "poise_pin");
        run_step(&mut wm, "layout tabbed");
        assert_eq!(told(wm.undo().unwrap().events), []);
        assert_eq!(keys(&wm), [1]);
    }

    /// A pin that was put on a screen waits for it, also on another port.
    #[test]
    fn a_fixed_pin_waits_for_its_screen() {
        let mut wm = desk();
        let side = Rect::new(1000.0, 0.0, 1000.0, 600.0);
        let plug = |wm: &mut WmState, port: &str| {
            let screen = OutputRef::new(port, "Acme", "M1", "77");
            let (id, _) = wm.add_output_detailed(port, "Acme", "M1", "77", side, 1.0, 60_000);
            (id, screen)
        };
        let (id, screen) = plug(&mut wm, "DP-2");
        run(&mut wm, "poise_pin");
        let place = PinPlace {
            output: screen,
            corner: PinCorner::TopLeft,
            x: 10.0,
            y: 20.0,
        };
        wm.apply(WmCommand::Pin(PinCommand::Place { key: 1, place }));
        assert_eq!(wm.pin_output(&wm.pins.list[0]), Some(id));
        wm.remove_output(id);
        assert_eq!(wm.pin_output(&wm.pins.list[0]), None);
        let (id, _) = plug(&mut wm, "DP-7");
        assert_eq!(wm.pin_output(&wm.pins.list[0]), Some(id));
        run(&mut wm, "poise_pin follow 1");
        assert_eq!(wm.pin_output(&wm.pins.list[0]), None);
    }

    #[test]
    fn pins_are_part_of_the_session() {
        let mut wm = desk();
        run(
            &mut wm,
            "poise_pin; poise_pin region 0 0 1 1; poise_pin tuck on",
        );
        let text = serde_json::to_string(&wm.session()).unwrap();
        let mut next = WmState::new();
        next.add_output("DP-1", Rect::new(0.0, 0.0, 1000.0, 600.0), 1.0);
        next.restore_session(serde_json::from_str(&text).unwrap())
            .unwrap();
        assert_eq!(next.pins.list, wm.pins.list);
        assert!(next.pins.tucked);
        run(&mut next, "poise_pin remove 1; poise_pin on");
        assert_eq!(keys(&next), [2, 3]);
    }
}
