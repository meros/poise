//! Workspace naming, lookup, rename, output moves and clean-up, matching sway.
//!
//! Every fallible operation returns `Err` with the message sway gives, and changes nothing then.

use poise_math::{Point, Rect};
use serde::{Deserialize, Serialize};

use crate::command::{CommandError, Direction, parse_workspace_num};
use crate::id::{NodeId, OutputId, WorkspaceId};
use crate::state::{WmEvent, WmState};

/// Names that mean "a workspace relative to the current one" and so cannot name a workspace.
const SPECIAL_WORKSPACE_NAMES: [&str; 7] = [
    "next",
    "prev",
    "next_on_output",
    "prev_on_output",
    "number",
    "back_and_forth",
    "current",
];

/// Sway `workspace <name> output <outputs...>`: the first connected output wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceAssignment {
    pub workspace: String,
    pub outputs: Vec<String>,
}

/// A workspace that a key binding switches to. A new output starts on the first one that is free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundWorkspace {
    pub name: String,
    /// `workspace number <name>`: taken as soon as any workspace has that number.
    pub by_number: bool,
}

impl BoundWorkspace {
    /// The workspace a binding's command switches to, if its first command is `workspace <name>`.
    #[must_use]
    pub fn from_command(command: &str) -> Option<Self> {
        let rest = command.trim().strip_prefix("workspace")?;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let mut target = rest.split([',', ';']).next()?.trim();
        if let Some(r) = target.strip_prefix("--no-auto-back-and-forth") {
            target = r.trim_start();
        }
        let number = target
            .strip_prefix("number")
            .filter(|r| r.starts_with(char::is_whitespace));
        let by_number = number.is_some();
        let name = number.unwrap_or(target).trim().trim_matches(['"', '\'']);
        if name.is_empty() || SPECIAL_WORKSPACE_NAMES.contains(&name) {
            return None;
        }
        Some(Self {
            name: name.to_string(),
            by_number,
        })
    }
}

/// The names a config can use for one output: connector name, or `make model serial`.
pub(crate) struct OutputNames<'a> {
    pub name: &'a str,
    pub identifier: String,
}

impl<'a> OutputNames<'a> {
    pub fn new(name: &'a str, make: &str, model: &str, serial: &str) -> Self {
        Self {
            name,
            identifier: format!("{make} {model} {serial}").trim().to_string(),
        }
    }

    fn matches(&self, wanted: &str) -> bool {
        wanted == self.name || wanted == self.identifier
    }
}

impl WmState {
    fn assignment(&self, workspace: &str) -> Option<&WorkspaceAssignment> {
        self.workspace_outputs
            .iter()
            .find(|a| a.workspace == workspace)
    }

    /// The connected output that the config assigns `workspace` to.
    pub(crate) fn assigned_output(&self, workspace: &str) -> Option<OutputId> {
        self.assignment(workspace)?
            .outputs
            .iter()
            .find_map(|o| self.find_output_by_name(o))
    }

    /// Whether `workspace` belongs on an output that is just being connected.
    pub(crate) fn is_assigned_to_new_output(
        &self,
        workspace: &str,
        output: &OutputNames<'_>,
    ) -> bool {
        let Some(assignment) = self.assignment(workspace) else {
            return false;
        };
        for wanted in &assignment.outputs {
            if self.find_output_by_name(wanted).is_some() {
                return false;
            }
            if output.matches(wanted) {
                return true;
            }
        }
        false
    }

    fn workspace_by_number(&self, num: i32) -> Option<WorkspaceId> {
        self.workspaces
            .values()
            .find(|w| w.num == Some(num))
            .map(|w| w.id)
    }

    /// Name of the workspace an output gets when it has none: a workspace assigned to it, else
    /// the first one a key binding switches to, else the lowest free number.
    pub(crate) fn next_workspace_name(&self, output: &OutputNames<'_>) -> String {
        let free = |name: &str| self.find_workspace_by_name(name).is_none();
        let assigned = self.workspace_outputs.iter().find(|a| {
            free(&a.workspace) && a.outputs.iter().any(|o| o == "*" || output.matches(o))
        });
        if let Some(a) = assigned {
            return a.workspace.clone();
        }
        let bound = self.workspace_bindings.iter().find(|b| {
            let number_taken = b.by_number
                && parse_workspace_num(&b.name)
                    .is_some_and(|n| self.workspace_by_number(n).is_some());
            let allowed_here = self
                .assignment(&b.name)
                .is_none_or(|a| a.outputs.iter().any(|o| o == "*" || output.matches(o)));
            !number_taken && free(&b.name) && allowed_here
        });
        if let Some(b) = bound {
            return b.name.clone();
        }
        (1..)
            .find(|n| self.workspace_by_number(*n).is_none())
            .unwrap_or(1)
            .to_string()
    }

    /// The name of a workspace that the user asks for on `output` without saying which: the lowest
    /// number that no workspace has and that does not belong to another output, as the user's own
    /// key for that number calls it.
    #[must_use]
    pub fn free_workspace_name(&self, output: OutputId) -> String {
        let name_of = |n: i32| {
            let bound = self.workspace_bindings.iter();
            bound
                .map(|b| &b.name)
                .find(|name| parse_workspace_num(name) == Some(n))
                .map_or_else(|| n.to_string(), Clone::clone)
        };
        let belongs_here = |name: &String| self.assigned_output(name).is_none_or(|o| o == output);
        (1..)
            .filter(|n| self.workspace_by_number(*n).is_none())
            .map(name_of)
            .find(belongs_here)
            .unwrap_or_default()
    }

    /// [`Self::next_workspace_name`] for an output that is already connected.
    pub(crate) fn next_workspace_name_on(&self, output: OutputId) -> String {
        let names = self.outputs.get(&output).map_or_else(
            || OutputNames::new("", "", "", ""),
            |o| OutputNames::new(&o.name, &o.make, &o.model, &o.serial),
        );
        self.next_workspace_name(&names)
    }

    /// The workspace that `workspace <name>` switches to, created when it does not exist yet.
    pub(crate) fn resolve_workspace_target(
        &mut self,
        name: &str,
        by_number: bool,
    ) -> Result<WorkspaceId, CommandError> {
        if by_number {
            if !name.starts_with(|c: char| c.is_ascii_digit()) {
                return Err(CommandError::Invalid(format!(
                    "Invalid workspace number '{name}'"
                )));
            }
            return Ok(self.find_or_create_workspace(name, true));
        }
        let relative = match name {
            "current" => self.active_workspace_id(),
            "next" => self.beside_active(1, true),
            "prev" => self.beside_active(-1, true),
            "next_on_output" => self.beside_active(1, false),
            "prev_on_output" => self.beside_active(-1, false),
            "back_and_forth" => {
                let Some(previous) = self.previous_workspace.clone() else {
                    return Err(CommandError::invalid("There is no previous workspace"));
                };
                return Ok(self.find_or_create_workspace(&previous, false));
            }
            _ => return Ok(self.find_or_create_workspace(name, false)),
        };
        relative.ok_or_else(|| CommandError::failed("No workspace to switch to"))
    }

    /// Workspaces on `output` in the order sway lists them: by number, then unnumbered ones.
    #[must_use]
    pub fn workspaces_on_output(&self, output: OutputId) -> Vec<WorkspaceId> {
        let mut list: Vec<_> = self
            .workspaces
            .values()
            .filter(|w| w.output == Some(output))
            .map(|w| (w.num.unwrap_or(i32::MAX), w.id))
            .collect();
        list.sort_unstable();
        list.into_iter().map(|(_, id)| id).collect()
    }

    /// The workspaces of `output`, the one it shows first and then the most recently used, as in
    /// `focus` of the output in `get_tree`.
    #[must_use]
    pub fn recent_workspaces(&self, output: OutputId) -> Vec<WorkspaceId> {
        let shown = self.outputs.get(&output).map(|o| o.active_workspace);
        let last_used = |ws: &WorkspaceId| {
            let root = self.workspaces.get(ws).map(|w| w.root);
            root.and_then(|r| self.containers.get(&r))
                .map_or(0, |c| c.focus_seq)
        };
        let mut list = self.workspaces_on_output(output);
        list.sort_by_key(|ws| (Some(*ws) != shown, std::cmp::Reverse(last_used(ws))));
        list
    }

    fn beside_active(&self, step: isize, across_outputs: bool) -> Option<WorkspaceId> {
        self.neighbour_workspace(self.active_workspace_id()?, step, across_outputs)
    }

    /// One step from the workspace `from`, going round at the ends. Across outputs, numbered
    /// workspaces come first, by number, and then the others, as in sway.
    #[must_use]
    pub fn neighbour_workspace(
        &self,
        from: WorkspaceId,
        step: isize,
        across_outputs: bool,
    ) -> Option<WorkspaceId> {
        let list = if across_outputs {
            let mut all: Vec<WorkspaceId> = self
                .outputs
                .keys()
                .flat_map(|o| self.workspaces_on_output(*o))
                .collect();
            all.sort_by_key(|id| {
                let num = self.workspaces.get(id).and_then(|ws| ws.num);
                (num.is_none(), num)
            });
            all
        } else {
            self.workspaces_on_output(self.workspaces.get(&from)?.output?)
        };
        let at = list.iter().position(|w| *w == from)?;
        let len = isize::try_from(list.len()).ok()?;
        let next = (isize::try_from(at).ok()? + step).rem_euclid(len);
        list.get(usize::try_from(next).ok()?).copied()
    }

    pub(crate) fn rename_workspace(
        &mut self,
        old: Option<&str>,
        old_is_number: bool,
        new: &str,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        let found = match old {
            Some(name) if old_is_number => {
                parse_workspace_num(name).and_then(|n| self.workspace_by_number(n))
            }
            Some(name) => self.find_workspace_by_name(name),
            None => self.active_workspace_id(),
        };
        let ws_id =
            found.ok_or_else(|| CommandError::invalid("There is no workspace with that name"))?;
        if SPECIAL_WORKSPACE_NAMES.contains(&new) {
            return Err(CommandError::Invalid(format!(
                "Cannot use special workspace name '{new}'"
            )));
        }
        match self.find_workspace_by_name(new) {
            Some(same) if same == ws_id => return Ok(()),
            Some(_) => return Err(CommandError::invalid("Workspace already exists")),
            None => {}
        }
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.num = parse_workspace_num(new);
            ws.name = new.to_string();
            events.push(WmEvent::WorkspaceRenamed {
                workspace: ws_id,
                name: new.to_string(),
            });
        }
        Ok(())
    }

    /// `move workspace to output <name|direction|current>`. In a direction it stops at the last
    /// output, where sway goes on from the other end: with two outputs the same move again, from
    /// a key that is held a little long, would bring the workspace back.
    pub(crate) fn move_workspace_to_output(
        &mut self,
        selected: Option<NodeId>,
        target: &str,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        let ws_id = match selected {
            Some(node) => self.workspace_of(node),
            None => self.active_workspace_id(),
        }
        .ok_or_else(|| CommandError::failed("No workspace to move"))?;
        // A direction counts from where the workspace is.
        let src = self.workspaces.get(&ws_id).and_then(|ws| ws.output);
        let dst = match src {
            Some(src) => match self.find_output_by_name(target) {
                None if let Some(dir) = Direction::parse(target) => {
                    self.output_in_direction(src, dir)
                }
                _ => self.output_by_name_or_direction(target, src, None),
            },
            None => self.resolve_output_target(target),
        }
        .ok_or_else(|| {
            CommandError::Failed(format!("Can't find output with name/direction '{target}'"))
        })?;
        // It belongs there now, before the outputs that it waits for.
        self.prefer_home(ws_id, dst);
        if src == Some(dst) {
            // As after a real move, and as in sway, its last window gets the focus.
            self.focus_workspace_by_id(ws_id, events);
            events.push(WmEvent::POINTER_FOLLOWS);
            return Ok(());
        }
        let mut name = String::new();
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.output = Some(dst);
            name.clone_from(&ws.name);
        }
        if let Some(out) = self.outputs.get_mut(&dst) {
            out.active_workspace = ws_id;
        }
        // As in sway, the source output picks a replacement before an empty workspace that this
        // one now covers goes away, so it does not get that name.
        if let Some(src) = src {
            self.ensure_output_has_active_workspace(src, events);
        }
        self.reap_empty_workspaces(events);
        self.focused_output = Some(dst);
        self.relayout_workspace(ws_id, events);
        events.push(WmEvent::WorkspaceMoved {
            workspace: ws_id,
            name,
        });
        self.focus_workspace_by_id(ws_id, events);
        events.push(WmEvent::POINTER_FOLLOWS);
        Ok(())
    }

    /// An output by name or identifier, or relative to the focused one. Past the last output in a
    /// direction it goes on from the other end, as in sway.
    pub(crate) fn resolve_output_target(&self, target: &str) -> Option<OutputId> {
        match self.focused_output {
            Some(current) => self.output_by_name_or_direction(target, current, None),
            None => self.find_output_by_name(target),
        }
    }

    /// The closest output that lies entirely beyond the `dir` edge of `from`.
    #[must_use]
    pub fn output_in_direction(&self, from: OutputId, dir: Direction) -> Option<OutputId> {
        let center = self.outputs.get(&from)?.rect.center();
        let found = self.outputs_beyond(from, center, dir);
        found
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, id)| id)
    }

    /// Like [`Self::output_in_direction`] with the distance measured from `point`, and past the
    /// last output it goes on from the opposite end, as in sway.
    pub(crate) fn output_from_point(
        &self,
        from: OutputId,
        point: Point,
        dir: Direction,
    ) -> Option<OutputId> {
        let nearest = self
            .outputs_beyond(from, point, dir)
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let farthest_behind = || {
            self.outputs_beyond(from, point, dir.opposite())
                .into_iter()
                .max_by(|a, b| a.0.total_cmp(&b.0))
        };
        nearest.or_else(farthest_behind).map(|(_, id)| id)
    }

    /// Outputs entirely beyond the `dir` edge of `from`, with their distance from `point`.
    fn outputs_beyond(&self, from: OutputId, point: Point, dir: Direction) -> Vec<(f32, OutputId)> {
        // Logical positions come from scaled modes, so touching edges can differ by a rounding.
        const SLACK: f32 = 1.0;
        let Some(from_rect) = self.outputs.get(&from).map(|o| o.rect) else {
            return Vec::new();
        };
        let distance = |r: Rect| {
            let dx = point.x - point.x.clamp(r.x, r.right());
            let dy = point.y - point.y.clamp(r.y, r.bottom());
            dx.hypot(dy)
        };
        self.outputs
            .values()
            .filter(|o| o.id != from)
            .filter(|o| match dir {
                Direction::Left => o.rect.right() <= from_rect.x + SLACK,
                Direction::Right => o.rect.x >= from_rect.right() - SLACK,
                Direction::Up => o.rect.bottom() <= from_rect.y + SLACK,
                Direction::Down => o.rect.y >= from_rect.bottom() - SLACK,
            })
            .map(|o| (distance(o.rect), o.id))
            .collect()
    }

    /// Remove workspaces that are empty and not shown on any output.
    pub(crate) fn reap_empty_workspaces(&mut self, events: &mut Vec<WmEvent>) {
        let dead: Vec<WorkspaceId> = self
            .workspaces
            .values()
            .filter(|ws| ws.floating.is_empty())
            .filter(|ws| ws.output.is_some_and(|o| self.outputs.contains_key(&o)))
            .filter(|ws| !self.outputs.values().any(|o| o.active_workspace == ws.id))
            .filter(|ws| {
                self.containers
                    .get(&ws.root)
                    .is_none_or(|root| root.children().is_empty())
            })
            .map(|ws| ws.id)
            .collect();
        if dead.is_empty() {
            return;
        }
        // Scratchpad windows remember the workspace they left; point them at a live one.
        if let Some(active) = self.active_workspace_id() {
            for node in self.scratchpad.clone() {
                if self.workspace_of(node).is_some_and(|ws| dead.contains(&ws)) {
                    self.rehome_hidden(node, active);
                }
            }
        }
        for ws_id in dead {
            let Some(last) = self.closing_workspace(ws_id) else {
                continue;
            };
            let root = last.workspace.root;
            self.workspaces.remove(&ws_id);
            self.containers.remove(&root);
            self.workspace_home.remove(&ws_id);
            self.output_last_active.retain(|_, w| *w != ws_id);
            if self.focused_node == Some(root) {
                self.focused_node = None;
            }
            events.push(WmEvent::WorkspaceDestroyed {
                workspace: ws_id,
                name: last.workspace.name.clone(),
                last: Box::new(last),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_sway_commands;

    fn run(wm: &mut WmState, commands: &str) -> Result<(), CommandError> {
        for cmd in parse_sway_commands(commands).expect("valid commands") {
            wm.try_apply(cmd).1?;
        }
        Ok(())
    }

    fn output(wm: &mut WmState, name: &str, x: f32, y: f32) -> OutputId {
        wm.add_output(name, Rect::new(x, y, 1000.0, 500.0), 1.0).0
    }

    /// `*` marks the workspace an output shows.
    fn listing(wm: &WmState) -> Vec<String> {
        wm.outputs
            .values()
            .flat_map(|o| {
                wm.workspaces_on_output(o.id).into_iter().map(|id| {
                    let mark = if o.active_workspace == id { "*" } else { "" };
                    format!("{}:{mark}{}", o.name, wm.workspaces[&id].name)
                })
            })
            .collect()
    }

    fn bindings(commands: &[&str]) -> Vec<BoundWorkspace> {
        commands
            .iter()
            .filter_map(|c| BoundWorkspace::from_command(c))
            .collect()
    }

    #[test]
    fn bound_workspaces_come_from_plain_workspace_commands() {
        let bound = bindings(&[
            "exec task-switch 1:t1a",
            "workspace number 17:w3",
            "workspace \"18:w 4\"; exec foo",
            "workspace next",
            "workspace number",
            "workspaces",
        ]);
        let names: Vec<_> = bound
            .iter()
            .map(|b| (b.name.as_str(), b.by_number))
            .collect();
        assert_eq!(names, [("17:w3", true), ("18:w 4", false)]);
    }

    #[test]
    fn new_outputs_start_on_assigned_then_bound_then_numbered_workspaces() {
        let mut wm = WmState::new();
        wm.workspace_bindings = bindings(&["workspace number 17:w3", "workspace number 33:wp"]);
        wm.workspace_outputs = vec![
            WorkspaceAssignment {
                workspace: "33:wp".into(),
                outputs: vec!["eDP-1".into()],
            },
            WorkspaceAssignment {
                workspace: "38:wy".into(),
                outputs: vec!["missing".into(), "Poise Virtual".into()],
            },
        ];
        output(&mut wm, "eDP-1", 0.0, 0.0);
        output(&mut wm, "DP-1", 1000.0, 0.0);
        output(&mut wm, "DP-2", 2000.0, 0.0);
        // DP-1 matches by "make model serial", and DP-2 finds 33:wp reserved for eDP-1.
        assert_eq!(listing(&wm), ["eDP-1:*33:wp", "DP-1:*38:wy", "DP-2:*17:w3"]);
        output(&mut wm, "DP-3", 3000.0, 0.0);
        assert_eq!(listing(&wm)[3], "DP-3:*1");
    }

    #[test]
    fn empty_workspaces_go_when_they_are_left() {
        let mut wm = WmState::new();
        output(&mut wm, "A", 0.0, 0.0);
        let (kept, _) = wm.open_window("app", "kept");
        run(&mut wm, "workspace 2; workspace 3").expect("switch");
        assert_eq!(listing(&wm), ["A:1", "A:*3"]);
        // A window closing on a hidden workspace empties it too.
        wm.close_window(kept);
        assert_eq!(listing(&wm), ["A:*3"]);
        assert!(
            wm.containers
                .values()
                .all(|c| wm.workspaces.contains_key(&c.workspace))
        );
    }

    #[test]
    fn scratchpad_windows_survive_the_workspace_they_came_from() {
        let mut wm = WmState::new();
        output(&mut wm, "A", 0.0, 0.0);
        let (win, _) = wm.open_window("app", "pad");
        run(&mut wm, "move scratchpad; workspace 2").expect("hide");
        assert_eq!(listing(&wm), ["A:*2"]);
        assert_eq!(wm.window_workspace(win), wm.active_workspace_id());
        run(&mut wm, "workspace 3; scratchpad show").expect("show");
        assert_eq!(wm.window_workspace(win), wm.active_workspace_id());
    }

    #[test]
    fn directions_need_an_output_beyond_that_edge() {
        let mut wm = WmState::new();
        let a = output(&mut wm, "A", 0.0, 0.0);
        // To the right and lower, then one below.
        let b = output(&mut wm, "B", 1000.0, 200.0);
        let c = output(&mut wm, "C", 0.0, 500.0);
        assert_eq!(wm.output_in_direction(a, Direction::Right), Some(b));
        assert_eq!(wm.output_in_direction(a, Direction::Down), Some(c));
        assert_eq!(wm.output_in_direction(a, Direction::Up), None);
        assert_eq!(wm.output_in_direction(b, Direction::Down), None);
        assert_eq!(wm.output_in_direction(b, Direction::Left), Some(a));
    }

    #[test]
    fn next_and_prev_go_by_number() {
        let mut wm = WmState::new();
        output(&mut wm, "A", 0.0, 0.0);
        wm.open_window("app", "one");
        output(&mut wm, "B", 1000.0, 0.0);
        run(&mut wm, "workspace 10").expect("switch");
        assert_eq!(listing(&wm), ["A:1", "A:*10", "B:*2"]);
        let mut visit = |cmd: &str| {
            run(&mut wm, cmd).expect("switch");
            let id = wm.active_workspace_id().expect("active");
            wm.workspaces[&id].name.clone()
        };
        assert_eq!(visit("workspace next"), "1");
        assert_eq!(visit("workspace next"), "2");
        assert_eq!(visit("workspace prev"), "1");
        assert_eq!(visit("workspace next_on_output"), "1");
        assert_eq!(visit("workspace back_and_forth"), "2");
    }
}
