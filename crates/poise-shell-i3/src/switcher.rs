//! The workspace switcher (`poise_workspace_switcher`): the workspaces of an output in a row, the
//! ones used last first.
//!
//! The first step shows the row and picks the workspace that was used before this one. Each step
//! moves the row by one place, and letting go of the modifier that the user holds goes to the
//! picked one. So a tap goes back one. **A step never switches:** the WM hears of it once, at the
//! end, and an Escape has nothing to undo.
//!
//! The modifier is whatever is down when it opens, so it works for any binding. There is no
//! release to miss: after every event the shell compares what is down with what was
//! ([`crate::ShellI3::check_switcher`]). When nothing is down at the first step, as for a gesture
//! or a program, that is a tap.
//!
//! [`Switcher`] knows which workspaces are in the row and where each is drawn. The stage
//! ([`crate::stage`]) shows them there.

use poise_config::{InputAction, Keymap};
use poise_desktop::{Align, Camera, Desktop, Motion, Overview, PictureLabel, SpaceId, View};
use poise_math::{Point, Rect};
use poise_shell::{Effect, Effects, Engine, KeyId, KeyReading, KeySource, Modifiers};
use poise_types::OutputId;
use poise_wm::{BoundWorkspace, PinChange, PinCommand, WmCommand, WmState, WorkspaceId};

use crate::ShellI3;
use crate::bindings::KeyEvent;
use crate::overview::{key_of, name_of, workspace_keys};
use crate::stage::Place;
use crate::window_switcher::RowKey;

/// How large every workspace in the row is.
const SCALE: f32 = 0.8;
/// Every one but the picked one, which is opaque.
const ASIDE: f32 = 0.85;
/// The row stops here. Further back is no longer "what I was doing".
const BACK_MAX: usize = 8;
/// The words below the picked one.
const CAPTION_GAP: f32 = 12.0;
const CAPTION: f32 = 40.0;

/// The keyboard and the modifiers on it that keep the switcher up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    pub source: KeySource,
    pub modifiers: Modifiers,
}

impl Held {
    /// What is down on `source`. Shift turns the direction round, so it counts only alone.
    pub(crate) fn now(eng: &dyn Engine, source: KeySource) -> Self {
        let all = eng.world().modifiers(source);
        let others = Modifiers {
            shift: false,
            ..all
        };
        let modifiers = if others == Modifiers::NONE {
            all
        } else {
            others
        };
        Self { source, modifiers }
    }

    pub(crate) fn is_down(self, eng: &dyn Engine) -> bool {
        self.modifiers != Modifiers::NONE && eng.world().modifiers(self.source).has(self.modifiers)
    }
}

/// What a press of a button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    Step {
        back: bool,
    },
    /// On the picked one.
    Go,
    /// On another screen.
    Away,
}

/// What stands below the picked workspace.
#[derive(Debug, Clone, Default, PartialEq)]
struct Caption {
    key: Option<String>,
    name: String,
    apps: String,
    pinned: bool,
}

/// What the look draws anew for.
pub type SwitcherKey = (u64, bool);

#[derive(Debug, Clone)]
pub struct Switcher {
    output: OutputId,
    held: Held,
    /// The workspace it started on, and then those used before it. One that goes away leaves.
    row: Vec<WorkspaceId>,
    /// The one in the middle, by its place in `row`.
    picked: usize,
    /// It ended, and everything goes back to where it is.
    ended: bool,
    keys: Option<Vec<(BoundWorkspace, String)>>,
    caption: Caption,
    changes: u64,
}

impl Switcher {
    /// The row of the focused output, with the last used workspace picked. `None` when there is no
    /// other to go to.
    #[must_use]
    pub fn open(wm: &WmState, held: Held) -> Option<Self> {
        let output = wm.focused_output?;
        let mut row = wm.recent_workspaces(output);
        row.truncate(BACK_MAX + 1);
        (row.len() > 1).then(|| Self {
            output,
            held,
            row,
            picked: 1,
            ended: false,
            keys: None,
            caption: Caption::default(),
            changes: 0,
        })
    }

    #[must_use]
    pub const fn held(&self) -> Held {
        self.held
    }

    /// One place further, or `back` towards where it started. It stops at both ends.
    pub fn step(&mut self, back: bool) {
        let last = self.row.len() - 1;
        self.picked = if back {
            self.picked.saturating_sub(1)
        } else {
            (self.picked + 1).min(last)
        };
        self.changes += 1;
    }

    #[must_use]
    pub fn picked(&self) -> WorkspaceId {
        self.row[self.picked]
    }

    #[must_use]
    pub fn row(&self) -> &[WorkspaceId] {
        &self.row
    }

    /// Take out the workspaces that are no longer on its output. `false` when the switcher has
    /// nothing to do any more: something else switched the workspace or the screen, or nothing is
    /// left to go to.
    pub fn keep_up(&mut self, wm: &WmState) -> bool {
        let start = self.row[0];
        let shown = wm.outputs.get(&self.output).map(|o| o.active_workspace);
        if wm.focused_output != Some(self.output) || shown != Some(start) {
            return false;
        }
        let picked = self.picked();
        let before = self.row.len();
        self.row
            .retain(|id| wm.workspaces.get(id).and_then(|w| w.output) == Some(self.output));
        if self.row.len() != before {
            // The next one takes the place of the picked one.
            let place = self.row.iter().position(|id| *id == picked);
            let last = self.row.len().saturating_sub(1);
            self.picked = place.unwrap_or(self.picked).min(last);
            self.changes += 1;
        }
        self.row.len() > 1
    }

    /// It ends. `go`: the user goes to the picked one, and the row stays where it is as it fades.
    /// Else the row goes back to where it started.
    pub fn end(&mut self, go: bool) {
        if !go {
            self.picked = 0;
        }
        self.ended = true;
        self.changes += 1;
    }

    /// Whether `wm` shows the workspace that it ended on.
    #[must_use]
    pub fn has_landed(&self, wm: &WmState) -> bool {
        let shown = wm.outputs.get(&self.output).map(|o| o.active_workspace);
        shown == Some(self.picked())
    }

    /// What goes to the picked workspace. Nothing when that is where the user is.
    #[must_use]
    pub fn target(&self, wm: &WmState) -> Option<WmCommand> {
        let name = &wm.workspaces.get(&self.picked())?.name;
        (self.picked != 0).then(|| WmCommand::FocusWorkspaceNoBackAndForth {
            name: name.clone(),
            by_number: false,
        })
    }

    /// What pins the picked workspace, or unpins it.
    #[must_use]
    pub fn pin(&self, wm: &WmState) -> Option<WmCommand> {
        let name = wm.workspaces.get(&self.picked())?.name.clone();
        Some(WmCommand::Pin(PinCommand::Workspace {
            name: Some(name),
            change: PinChange::Toggle,
        }))
    }

    #[must_use]
    pub fn click(&self, at: Point, wm: &WmState) -> Click {
        let Some((screen, middle)) = self.places(wm) else {
            return Click::Away;
        };
        if !screen.contains(at) {
            Click::Away
        } else if at.x < middle.x {
            Click::Step { back: true }
        } else if at.x > middle.right() {
            Click::Step { back: false }
        } else {
            Click::Go
        }
    }

    /// The screen, and where the windows of the picked workspace are on it.
    fn places(&self, wm: &WmState) -> Option<(Rect, Rect)> {
        let output = wm.outputs.get(&self.output)?;
        let camera = camera(output.rect, 0.0);
        Some((output.rect, camera.rect_to_screen(output.usable_area)))
    }

    #[must_use]
    pub const fn key(&self) -> SwitcherKey {
        (self.changes, self.ended)
    }

    /// Read what the picked workspace is called and what is on it, before it is drawn.
    pub fn read(&mut self, wm: &WmState, keymap: &Keymap) {
        let Some(ws) = wm.workspaces.get(&self.picked()) else {
            return;
        };
        let keys = self.keys.get_or_insert_with(|| workspace_keys(keymap));
        let key = key_of(keys, &ws.name, ws.num);
        let apps = wm.windows_on(ws.id).into_iter().filter_map(|w| {
            let leaf = wm.containers.get(wm.window_to_node.get(&w)?)?.as_leaf()?;
            Some(leaf.app_id.as_str())
        });
        let caption = Caption {
            name: name_of(ws.title.as_deref(), &ws.name, ws.num, key.as_deref()),
            apps: names_of(apps),
            pinned: wm.is_workspace_pinned(ws.id),
            key,
        };
        if caption != self.caption {
            self.caption = caption;
            self.changes += 1;
        }
    }

    /// The spaces of the row.
    pub fn spaces<'a>(&'a self, desktop: &'a Desktop) -> impl Iterator<Item = SpaceId> + 'a {
        let ids = desktop.spaces.iter().map(|s| s.id);
        ids.filter(|id| self.row.contains(&WorkspaceId::from(*id)))
    }

    /// Put the spaces of the row where they are now, with the words below the picked one.
    pub fn arrange(&self, desktop: &mut Desktop, wm: &WmState) {
        let Some((screen, middle)) = self.places(wm) else {
            return;
        };
        // From one to the next. Of the room beside the middle one, a third is the gap, and the
        // rest shows the neighbour.
        let beside = ((screen.w - middle.w) * 0.5).max(0.0);
        let step = middle.w + (beside / 3.0).max(12.0);
        for space in &mut desktop.spaces {
            let id = WorkspaceId::from(space.id);
            let Some(place) = self.row.iter().position(|w| *w == id) else {
                continue;
            };
            // The strip scrolls. The still space above it does not.
            let strip = wm
                .strip_scroll(id)
                .filter(|_| space.id == SpaceId::from(id));
            let seen = |camera: Camera, opacity| {
                (camera.scrolled(strip.unwrap_or(0.0))).view(opacity, Motion::Settle)
            };
            let along = |from: usize| camera(screen, (place as f32 - from as f32) * step);
            let view = match (self.ended, place == self.picked) {
                (true, _) if wm.is_workspace_shown(id) => seen(whole(screen), 1.0),
                (true, _) => seen(along(self.picked), 0.0),
                (false, true) => seen(along(self.picked), 1.0),
                (false, false) => seen(along(self.picked), ASIDE),
            };
            Place {
                view,
                clip: screen,
                // The whole row comes in by one place.
                enter_from: Some(seen(along(0), 0.0)),
            }
            .put(space);
        }
        let away = View {
            opacity: 0.0,
            motion: Motion::Settle,
            ..View::REST
        };
        let caption = &self.caption;
        desktop.overviews.push(Overview {
            output: self.output,
            rect: screen,
            view: View {
                opacity: if self.ended { 0.0 } else { 1.0 },
                ..away
            },
            enter_from: away,
            labels: vec![PictureLabel {
                // The words change in their place.
                space: None,
                rect: Rect::new(
                    middle.x,
                    (middle.bottom() + CAPTION_GAP).min(screen.bottom() - CAPTION),
                    middle.w,
                    CAPTION,
                ),
                key: caption.key.clone(),
                name: caption.name.clone(),
                note: caption.apps.clone(),
                note_names: None,
                current: self.picked == 0,
                align: Align::Middle,
                in_row: true,
                pinned: caption.pinned,
            }],
            new_place: None,
            outlines: Vec::new(),
            mark: None,
            mark_stays: false,
            plate: None,
            asking: Vec::new(),
            search: None,
            names: Vec::new(),
        });
    }
}

/// A workspace of `screen` in the row, `dx` right of the middle.
fn camera(screen: Rect, dx: f32) -> Camera {
    Camera {
        pivot: screen.center(),
        offset: Point::new(dx, 0.0),
        scale: SCALE,
        scroll: 0.0,
    }
}

fn whole(screen: Rect) -> Camera {
    Camera {
        scale: 1.0,
        ..camera(screen, 0.0)
    }
}

/// What the app `id` is called.
pub(crate) fn app_name(id: &str) -> &str {
    match id {
        "" => "window",
        "Alacritty" => "Terminal",
        // An installed web app is `chrome-<32 letters>-Default`.
        "google-chrome" => "Chrome",
        id if id.starts_with("chrome-") => "Chrome",
        id => id,
    }
}

/// The apps on a workspace, each once and at most three.
fn names_of<'a>(app_ids: impl Iterator<Item = &'a str>) -> String {
    let mut names: Vec<&str> = Vec::new();
    for id in app_ids {
        let name = app_name(id);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let more = names.len().saturating_sub(3);
    names.truncate(3);
    match (names.is_empty(), more) {
        (true, _) => "empty".to_string(),
        (_, 0) => names.join(", "),
        _ => format!("{} +{more}", names.join(", ")),
    }
}

/// Whether a binding steps the switcher that is up: that of the `windows`, or this one.
fn steps(action: &InputAction, windows: bool) -> bool {
    let is_step = |c: &WmCommand| match c {
        WmCommand::StepSwitcher { .. } => !windows,
        WmCommand::StepWindowSwitcher { .. } => windows,
        _ => false,
    };
    match action {
        InputAction::Wm(command) => is_step(command),
        InputAction::WmSequence { commands, .. } => commands.iter().any(is_step),
        _ => false,
    }
}

impl ShellI3 {
    /// `poise_workspace_switcher` was run.
    pub(crate) fn step_switcher(&mut self, eng: &mut dyn Engine, back: bool, fx: &mut Effects) {
        if eng.world().locked() {
            return;
        }
        let source = self.binding_from.unwrap_or(KeyId::SEAT);
        let held = Held::now(eng, source);
        if self.stage.step_switcher(back, held, &self.wm) {
            fx.push(Effect::Redraw);
        }
    }

    /// After anything happened: the switcher ends when the user let go of what they held, or when
    /// something else took them elsewhere. The WM switches in this same call.
    pub(crate) fn check_switcher(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        let Some(held) = self.stage.keep_switcher_up(&self.wm) else {
            return;
        };
        if !held.is_down(eng) {
            let commands = self.stage.end_switcher(true, &self.wm);
            self.go(eng, commands, fx);
        }
    }

    /// A key while this switcher or that of the windows is up: they are all its own. `false` when it
    /// is not up, or the key comes up.
    pub(crate) fn switcher_key(
        &mut self,
        eng: &mut dyn Engine,
        key: &KeyEvent<'_>,
        fx: &mut Effects,
    ) -> bool {
        let windows = self.stage.window_switcher().is_some();
        if !(self.stage.shows_row() || windows) || !key.pressed || key.held {
            return false;
        }
        // No tap, no repeat and no binding of a release.
        self.forget_last_press();
        let readings = || key.readings.binding.iter().chain([&key.readings.text]);
        let is = |name: &str| readings().any(|r: &KeyReading| r.key.eq_ignore_ascii_case(name));
        fx.push(Effect::Redraw);
        if is("escape") {
            self.stage.end_switcher(false, &self.wm);
            self.stage.end_window_switcher(false, &self.wm);
            return true;
        }
        if let Some(does) = readings().find_map(|r| self.stage.window_switcher()?.key(r)) {
            match does {
                RowKey::Step { back } => {
                    self.stage.step_window_switcher(back, None, &self.wm);
                }
                RowKey::Go => self.leave_window_switcher(eng, true, fx),
            }
            return true;
        }
        if is("p") && !windows {
            let commands = self.stage.pin_picked(&self.wm);
            self.go(eng, commands, fx);
            return true;
        }
        let mode = &self.wm.active_binding_mode;
        let bound = (self.keymap).bound_reading(mode, &key.readings.binding, true, false);
        // The keys of the machine, such as those for the volume, work as always.
        let action = bound
            .filter(|(r, b)| steps(&b.action, windows) || r.key.starts_with("xf86"))
            .map(|(_, b)| b.action.clone());
        if let Some(action) = action {
            self.run_binding(eng, key.id.source, action, fx);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_apps_are_named_once_and_at_most_three() {
        let of = |ids: &[&str]| names_of(ids.iter().copied());
        assert_eq!(of(&[]), "empty");
        assert_eq!(of(&["Alacritty", "Alacritty"]), "Terminal");
        assert_eq!(of(&["google-chrome", "chrome-abc-Default"]), "Chrome");
        assert_eq!(of(&["a", "b", "", "c", "d"]), "a, b, window +2");
    }

    fn wm(workspaces: usize) -> WmState {
        let mut wm = WmState::new();
        wm.add_output("A", Rect::new(0.0, 0.0, 1600.0, 1000.0), 1.0);
        for i in 1..=workspaces {
            let _ = wm.run_commands(&format!("workspace {i}"));
            wm.open_window("w", "app");
        }
        wm
    }

    const HELD: Held = Held {
        source: KeyId::SEAT,
        modifiers: Modifiers::SUPER,
    };

    fn names(wm: &WmState, s: &Switcher) -> Vec<String> {
        s.row()
            .iter()
            .map(|w| wm.workspaces[w].name.clone())
            .collect()
    }

    #[test]
    fn the_row_has_the_last_used_first_and_ends_at_eight_back() {
        let mut desk = wm(12);
        let _ = desk.run_commands("workspace 3");
        let s = Switcher::open(&desk, HELD).unwrap();
        let want = ["3", "12", "11", "10", "9", "8", "7", "6", "5"];
        assert_eq!(names(&desk, &s), want);
        assert!(Switcher::open(&wm(1), HELD).is_none());
    }

    #[test]
    fn it_stops_at_both_ends_and_goes_nowhere_from_the_start() {
        let desk = wm(3);
        let mut s = Switcher::open(&desk, HELD).unwrap();
        for _ in 0..5 {
            s.step(false);
        }
        assert_eq!(s.picked, 2);
        for _ in 0..5 {
            s.step(true);
        }
        assert_eq!((s.picked, s.target(&desk)), (0, None));
    }

    #[test]
    fn a_workspace_that_goes_leaves_the_row_and_another_one_shown_ends_it() {
        let mut desk = wm(4);
        let mut s = Switcher::open(&desk, HELD).unwrap();
        s.step(false);
        let second = s.picked();
        let window = desk.windows_on(second)[0];
        let _ = desk.close_window(window);
        assert!(s.keep_up(&desk));
        assert_eq!(names(&desk, &s), ["4", "3", "1"]);
        assert_eq!(desk.workspaces[&s.picked()].name, "1");
        let _ = desk.run_commands("workspace 1");
        assert!(!s.keep_up(&desk));
    }
}
