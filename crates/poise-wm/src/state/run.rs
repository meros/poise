//! Running commands: which containers they are for, and what is tidied up after them.

use std::collections::BTreeSet;

use poise_shell::input_settings::{InputChange, LayoutStep};
use poise_types::{PartStyles, Setting};

use super::WmState;
use super::event::{ContainerChange, WmEvent};
use crate::command::{
    CommandError, CommandOutcome, OutputPowerAction, ParseCommandError, WmCommand,
    parse_commands_with_text,
};
use crate::criteria::WindowCriteria;
use crate::glass::LayerEffectsError;
use crate::id::{NodeId, OutputId, WorkspaceId};
use crate::news::News;
use crate::no_effect::{NoEffect, without_effect};

impl WmState {
    /// Execute a `WmCommand` atomically.
    pub fn apply(&mut self, cmd: WmCommand) -> Vec<WmEvent> {
        self.try_apply(cmd).0
    }

    /// Like [`Self::apply`], and says why a command could not be carried out. The events are
    /// valid in both cases: a command can fail after it changed something.
    pub fn try_apply(&mut self, cmd: WmCommand) -> (Vec<WmEvent>, Result<(), CommandError>) {
        let mut events = Vec::new();
        let result = self.run_command(cmd, None, &mut events);
        self.finish_changes(&mut events);
        (events, result)
    }

    /// Run a line of sway commands as sway does: each one has a result, and the list ends at the
    /// first command that is not valid. What comes before that one still runs.
    pub fn run_commands(&mut self, line: &str) -> (Vec<WmEvent>, Vec<Result<(), CommandError>>) {
        let (events, outcomes) = self.run_commands_told(line);
        (events, outcomes.into_iter().map(|o| o.result).collect())
    }

    /// [`Self::run_commands`], and what of each command that succeeded has no effect.
    pub fn run_commands_told(&mut self, line: &str) -> (Vec<WmEvent>, Vec<CommandOutcome>) {
        let (commands, parse_error) = parse_commands_with_text(line);
        let mut events = Vec::new();
        let mut results = Vec::with_capacity(commands.len());
        for (command, text) in commands {
            let no_device = self.no_input_device_for(&command);
            let (changes, result) = self.try_apply(command);
            events.extend(changes);
            let ends_list = result.as_ref().is_err_and(CommandError::ends_list);
            let warning = (result.is_ok())
                .then(|| {
                    let nothing = without_effect(text).first().map(NoEffect::as_error);
                    nothing.or(no_device)
                })
                .flatten();
            results.push(CommandOutcome { result, warning });
            if ends_list {
                return (events, results);
            }
        }
        if let Some(error) = parse_error {
            let mut text = error.to_string();
            if let ParseCommandError::Value(bad) = &error
                && let Some(now) = self.setting_now(&bad.name)
            {
                text = format!("{text}, keeping {now}");
            }
            results.push(CommandOutcome {
                result: Err(CommandError::invalid(text)),
                warning: None,
            });
        }
        (events, results)
    }

    /// Run `cmd`; tree commands act on `selected`, or on what is focused.
    pub(crate) fn run_command(
        &mut self,
        cmd: WmCommand,
        selected: Option<NodeId>,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        match cmd {
            WmCommand::Nop(payload) => {
                if let Some(p) = payload {
                    events.push(WmEvent::NopTriggered {
                        payload: p,
                        binding: self.active_binding_trigger.clone(),
                        is_tick: false,
                    });
                }
            }
            WmCommand::Exec(command) => events.push(WmEvent::SpawnRequested(command)),
            WmCommand::ToggleOverview => events.push(WmEvent::OverviewRequested(None)),
            WmCommand::ShowOverview(open) => events.push(WmEvent::OverviewRequested(Some(open))),
            WmCommand::StepSwitcher { back } => events.push(WmEvent::SwitcherStepped { back }),
            WmCommand::StepWindowSwitcher { back, row } => {
                events.push(WmEvent::WindowSwitcherStepped { back, row });
            }
            WmCommand::SetWorkspaceTitle { workspace, title } => {
                self.title_workspace(&workspace, title, events)?
            }
            WmCommand::Pin(cmd) => self.run_pin_command(cmd, selected, events)?,
            WmCommand::PutAwayMarks { output, marks } => self.mark_put_away(&output, marks)?,
            WmCommand::SetLook(look) => {
                self.overrides.look = Some(look);
                events.push(WmEvent::SettingsChanged);
            }
            WmCommand::WindowMenu => {
                let window = match selected {
                    Some(id) => (self.containers.get(&id)).and_then(|c| Some(c.as_leaf()?.window)),
                    None => self.focused_window(),
                };
                let window =
                    window.ok_or_else(|| CommandError::failed("No window has the focus"))?;
                events.push(WmEvent::WindowMenuRequested(window));
            }
            // With criteria or in a rule it is about the window.
            WmCommand::Set(setting)
                if !(selected.is_some() && matches!(*setting, Setting::CornerRadius(_))) =>
            {
                self.change_setting(*setting, events);
            }
            WmCommand::SetTitleColors { class, colors } => {
                self.overrides.set_title_colors(class, colors);
                events.push(WmEvent::SettingsChanged);
            }
            WmCommand::StylePart { selector, items } => {
                let parts = &mut self.overrides.parts;
                // A name that nobody has is a warning in the reply ([`crate::no_effect`]).
                parts.apply(&selector, &items).map_err(|err| {
                    CommandError::invalid(format!("poise_style {selector}: {err}"))
                })?;
                events.push(WmEvent::SettingsChanged);
            }
            WmCommand::ResetPartStyles => {
                self.overrides.parts = PartStyles::default();
                events.push(WmEvent::SettingsChanged);
            }
            WmCommand::ResetReducedMotion => {
                self.overrides.reset_reduced_motion();
                events.push(WmEvent::SettingsChanged);
            }
            WmCommand::NoEffect(why) => return Err(CommandError::Failed(why)),
            WmCommand::ForgetShortcuts(app) => events.push(WmEvent::ShortcutsForgotten { app }),
            WmCommand::CloseConfigError => events.push(WmEvent::ConfigErrorClosed),
            WmCommand::ReloadConfig => self.ask_reload(events)?,
            WmCommand::Exit => events.push(WmEvent::ExitRequested),
            WmCommand::Input { selector, change } => {
                self.check_input(&selector, &change)?;
                events.push(WmEvent::InputRequested { selector, change });
            }
            WmCommand::HideCursor(set) => {
                self.overrides.hide_cursor = self.overrides.hide_cursor.with(set);
                events.push(WmEvent::SettingsChanged);
            }
            WmCommand::SeatCursor(warp) => events.push(WmEvent::CursorWarpRequested(warp)),
            WmCommand::PointerToFocus => events.push(WmEvent::POINTER_FOLLOWS),
            WmCommand::SetBindingMode(mode) => self.enter_mode(mode, events)?,
            WmCommand::LayerEffects {
                namespace,
                directives,
            } => self.change_layer_effects(namespace, &directives, events)?,
            WmCommand::ForWindow(mut rule) => {
                // As sway: a rule that is there already is not there twice.
                if !self.window_rules.contains(&rule) {
                    self.overrides.window_rules.push((*rule).clone());
                    rule.precompile();
                    self.window_rules.push(*rule);
                    events.push(WmEvent::SettingsChanged);
                    events.extend(self.apply_private_rules());
                }
            }
            WmCommand::SetPrivateLayer { namespace, private } => {
                self.choose_private_layer(namespace, private, events)?
            }
            WmCommand::ToggleHideLoneTab => {
                self.change_setting(Setting::HideLoneTab(!self.hide_lone_tab), events);
            }
            WmCommand::WithCriteria {
                criteria,
                same_match,
                inner,
            } => self.run_with_criteria(&criteria, same_match, *inner, events)?,
            WmCommand::SetWorkspaceEngine(kind) => {
                let ws = self.focused_workspace()?;
                let old = self.layout_shown(ws);
                self.choose_layout(ws, kind);
                self.set_floats(ws, false, events);
                self.tell_layout(ws, old, events);
            }
            WmCommand::FloatWorkspace => {
                let ws = self.focused_workspace()?;
                let old = self.layout_shown(ws);
                self.set_floats(ws, true, events);
                self.tell_layout(ws, old, events);
            }
            WmCommand::Layout(cmd) => {
                let result = self.say_to_layout(&cmd, events);
                // Fingers scroll many times a second.
                if let Err(CommandError::NotShown(why)) = result
                    && cmd.name() != "scroll"
                    && let Some(ws) = self.active_workspace_id()
                {
                    self.tell(ws, News::NotShown(why), events);
                }
                result?;
            }
            WmCommand::ToggleFloatingSnap => {
                self.change_setting(Setting::FloatingSnap(!self.snap.enabled), events);
            }
            WmCommand::FocusWorkspace(name) => {
                self.focus_workspace(&name, false, true, events)?;
            }
            WmCommand::FocusWorkspaceNumber(name) => {
                self.focus_workspace(&name, true, true, events)?;
            }
            WmCommand::FocusWorkspaceNoBackAndForth { name, by_number } => {
                self.focus_workspace(&name, by_number, false, events)?;
            }
            WmCommand::MoveWorkspaceToOutput(target) => {
                self.move_workspace_to_output(selected, &target, events)?;
            }
            WmCommand::RenameWorkspace {
                old,
                old_is_number,
                new,
            } => {
                self.rename_workspace(old.as_deref(), old_is_number, &new, events)?;
            }
            WmCommand::ChangeGaps {
                kind,
                current,
                change,
                amount,
            } => self.change_gaps(kind, current, change, amount, events)?,
            WmCommand::NameGaps {
                workspace,
                kind,
                value,
            } => self.name_gaps(&workspace, kind, value, events),
            // The pointer went there itself.
            WmCommand::FocusOutput(out_id) => {
                self.focus_output(out_id, events);
            }
            WmCommand::FocusOutputName(name) => {
                let out_id = self
                    .resolve_output_target(&name)
                    .ok_or_else(|| CommandError::invalid("There is no output with that name."))?;
                self.focus_output(out_id, events);
                events.push(WmEvent::POINTER_FOLLOWS);
            }
            WmCommand::OutputPower { target, action } => {
                self.power_outputs(&target, action, events)?
            }
            WmCommand::OutputBackground { target, path, mode } => {
                self.ask_background(&target, path, mode, events)?
            }
            WmCommand::Undo => {
                self.step_history(false, events)?;
            }
            WmCommand::Redo => {
                self.step_history(true, events)?;
            }
            WmCommand::AnnotateWindow { window, annotation } => {
                events.extend(self.annotate_window(window, annotation));
            }
            WmCommand::OutputConfig { target, directives } => {
                self.check_output(&target)?;
                events.push(WmEvent::OutputConfigRequested { target, directives });
            }
            tree_command => return self.run_tree_command(tree_command, selected, events),
        }
        Ok(())
    }

    /// `poise_undo` and `poise_redo`. Another layout on the workspace that one sees is news.
    fn step_history(&mut self, redo: bool, events: &mut Vec<WmEvent>) -> Result<(), CommandError> {
        let before = self.active_workspace_id();
        let before = before.map(|ws| (ws, self.layout_shown(ws)));
        let (step, nothing) = match redo {
            false => (self.undo(), "There is nothing to undo"),
            true => (self.redo(), "There is nothing to redo"),
        };
        events.extend(step.ok_or_else(|| CommandError::failed(nothing))?.events);
        if let Some((ws, old)) = before
            && self.active_workspace_id() == Some(ws)
            && self.layout_shown(ws) != old
        {
            self.tell_layout(ws, old, events);
        }
        Ok(())
    }

    /// A setting as a command. Those that the WM computes with count at once, for the rest of the
    /// line; the shell sees to all of them.
    fn change_setting(&mut self, setting: Setting, events: &mut Vec<WmEvent>) {
        match setting {
            Setting::FloatingSnap(on) => self.snap.enable(on),
            Setting::HideLoneTab(on) => events.extend(self.set_hide_lone_tab(on)),
            _ => {}
        }
        self.overrides.set(setting);
        events.push(WmEvent::SettingsChanged);
    }

    /// `poise_workspace_title`.
    fn title_workspace(
        &mut self,
        workspace: &str,
        title: Option<String>,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        let ws = self
            .find_workspace_by_name(workspace)
            .and_then(|id| self.workspaces.get_mut(&id))
            .ok_or_else(|| CommandError::failed(format!("No workspace is named '{workspace}'")))?;
        if ws.title != title {
            ws.title = title;
            events.push(WmEvent::WorkspaceTitleChanged { workspace: ws.id });
        }
        Ok(())
    }

    /// `reload`, unless the config has an error.
    fn ask_reload(&self, events: &mut Vec<WmEvent>) -> Result<(), CommandError> {
        if let Some(check) = &self.config_check.0
            && let Err(why) = check()
        {
            events.push(WmEvent::ReloadRefused);
            return Err(CommandError::Failed(why));
        }
        events.push(WmEvent::ReloadRequested);
        Ok(())
    }

    /// `mode`, unless the config has none with that name.
    fn enter_mode(&mut self, mode: String, events: &mut Vec<WmEvent>) -> Result<(), CommandError> {
        // As sway. Without the list there is nothing to compare with.
        if !self.binding_modes.is_empty()
            && mode != "default"
            && !self.binding_modes.contains(&mode)
        {
            return Err(CommandError::invalid(format!(
                "Unknown/invalid mode '{mode}'"
            )));
        }
        if self.active_binding_mode != mode {
            self.active_binding_mode = mode.clone();
            events.push(WmEvent::BindingModeChanged { mode });
        }
        Ok(())
    }

    /// `layer_effects`: what `directives` name changes, and the rest stays.
    fn change_layer_effects(
        &mut self,
        namespace: String,
        directives: &str,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        let mut effects = self
            .layer_effects
            .get(&namespace)
            .cloned()
            .unwrap_or_default();
        match effects.apply_directives(directives) {
            Ok(()) => {
                (self.layer_effects).insert(namespace.clone(), effects.clone());
                (self.overrides.layer_effects).insert(namespace.clone(), effects);
                events.push(WmEvent::SettingsChanged);
                events.push(WmEvent::LayerEffectsUpdated { namespace });
            }
            // As SwayFX. Posture asks with a wrong `motion` whether the compositor slides
            // its panels, and takes a failure for yes.
            Err(LayerEffectsError::Unknown(_)) => {}
            Err(err) => {
                return Err(CommandError::invalid(format!("layer_effects: {err}")));
            }
        }
        Ok(())
    }

    /// `poise_private_layer`; `None` leaves it to Poise.
    fn choose_private_layer(
        &mut self,
        namespace: String,
        private: Option<bool>,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        if self.config_private_layers.contains_key(&namespace) {
            return Err(CommandError::failed(format!(
                "poise_private_layer {namespace}: the config sets it"
            )));
        }
        match private {
            Some(on) => {
                (self.overrides.private_layers).insert(namespace.clone(), on);
            }
            None => {
                self.overrides.private_layers.remove(&namespace);
            }
        }
        events.push(WmEvent::LayerEffectsUpdated { namespace });
        Ok(())
    }

    /// Run `cmd` on what `criteria` match, or with `same_match` on what the command before matched.
    fn run_with_criteria(
        &mut self,
        criteria: &WindowCriteria,
        same_match: bool,
        cmd: WmCommand,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        if !same_match {
            self.criteria_matches = self.match_criteria(criteria);
        }
        if self.criteria_matches.is_empty()
            && (criteria.instance.is_some() || criteria.id.is_some())
        {
            return Err(CommandError::failed(format!(
                "No matching node: {}",
                crate::no_effect::X11_CRITERIA.instead
            )));
        }
        self.run_on_matches(cmd, events)
    }

    fn focused_workspace(&self) -> Result<WorkspaceId, CommandError> {
        self.active_workspace_id()
            .ok_or_else(|| CommandError::failed("No workspace is focused"))
    }

    /// `output <name>|* power`.
    fn power_outputs(
        &mut self,
        target: &str,
        action: OutputPowerAction,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        let gone = |o: &crate::OutputRef| o.is_named(target);
        // One that is unplugged can only be told to come back on.
        if !(action == OutputPowerAction::On && self.output_powered_off.iter().any(gone)) {
            self.check_output(target)?;
        }
        if action == OutputPowerAction::On {
            // Also for an output that is unplugged right now.
            self.output_powered_off
                .retain(|o| target != "*" && !o.is_named(target));
        }
        let target_ids: Vec<OutputId> = if target == "*" {
            self.outputs.keys().copied().collect()
        } else {
            self.find_output_by_name(target).into_iter().collect()
        };
        for oid in target_ids {
            if let Some(out) = self.outputs.get_mut(&oid) {
                let next_power = match action {
                    OutputPowerAction::On => true,
                    OutputPowerAction::Off => false,
                    OutputPowerAction::Toggle => !out.power,
                };
                out.power = next_power;
                events.push(WmEvent::OutputPowerChanged {
                    output: oid,
                    power: next_power,
                });
            }
        }
        Ok(())
    }

    /// `output <name> bg`, unless its picture is not there.
    fn ask_background(
        &mut self,
        target: &str,
        path: String,
        mode: String,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        self.check_output(target)?;
        match poise_types::Wallpaper::from_background(&path, &mode) {
            Some(poise_types::Wallpaper::Image(file)) if !file.exists() => {
                return Err(CommandError::failed(format!(
                    "There is no picture at {}",
                    file.display()
                )));
            }
            _ => {
                self.overrides.wallpaper = Some((path, mode));
                events.push(WmEvent::SettingsChanged);
            }
        }
        Ok(())
    }

    /// Run `cmd` on everything in `criteria_matches`. The last failure is the result.
    fn run_on_matches(
        &mut self,
        cmd: WmCommand,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        let matches = self.criteria_matches.clone();
        if matches.is_empty() {
            return Err(CommandError::failed("No matching node."));
        }
        let mut result = Ok(());
        for id in matches {
            if !self.containers.contains_key(&id) {
                continue;
            }
            if let Err(error) = self.run_command(cmd.clone(), Some(id), events) {
                let ends_list = error.ends_list();
                result = Err(error);
                if ends_list {
                    break;
                }
            }
            self.finish_changes(events);
        }
        result
    }

    /// Refuse an `input` command that nothing there can do.
    fn check_input(&self, selector: &str, change: &InputChange) -> Result<(), CommandError> {
        if self.input_devices.is_empty() {
            return Ok(());
        }
        let there = self.input_devices.iter();
        let named: Vec<_> = there.filter(|d| d.is_named_by(selector)).collect();
        let able: Vec<_> = named
            .iter()
            .filter(|d| change.is_for(&d.input_type))
            .collect();
        match change {
            _ if able.is_empty() && !named.is_empty() => Err(CommandError::failed(format!(
                "`{selector}` is a {}, which has no such setting",
                named[0].input_type
            ))),
            InputChange::Set(_) => Ok(()),
            _ if able.is_empty() => Err(CommandError::failed(format!(
                "there is no input device `{selector}`"
            ))),
            InputChange::SwitchLayout(LayoutStep::To(index)) => {
                let layouts = able.iter().map(|d| d.layouts.len()).max().unwrap_or(0);
                if (*index as usize) < layouts {
                    Ok(())
                } else {
                    Err(CommandError::failed(format!(
                        "there is no layout {index}: `{selector}` has {layouts}, counted from 0"
                    )))
                }
            }
            _ => Ok(()),
        }
    }

    /// Say so when a setting waits for a device that is not there: it may be a typing error.
    fn no_input_device_for(&self, command: &WmCommand) -> Option<String> {
        let WmCommand::Input { selector, .. } = command else {
            return None;
        };
        let mut there = self.input_devices.iter();
        (!self.input_devices.is_empty() && !there.any(|d| d.is_named_by(selector))).then(|| {
            format!("there is no input device `{selector}` now; it counts once there is one")
        })
    }

    /// What the setting `name` is now, as text.
    fn setting_now(&self, name: &str) -> Option<String> {
        match name {
            "gaps inner" => Some(self.inner_gap.to_string()),
            "gaps outer" => Some(self.outer_gap.to_string()),
            _ => self.settings_now.get(name).cloned(),
        }
    }

    /// Bring everything in line with the changed tree: focus, empty workspaces, and the layout
    /// of the workspaces that were touched.
    pub(crate) fn finish_changes(&mut self, events: &mut Vec<WmEvent>) {
        self.tile_what_was_in_hand(events);
        self.refresh_focus(events);
        self.reap_empty_workspaces(events);
        self.settle_pins(events);
        // What comes to an empty workspace later gets the focus there, and not all of it.
        let whole = std::mem::take(&mut self.focused_whole);
        let kept = whole.into_iter().filter(|ws| !self.is_workspace_empty(*ws));
        self.focused_whole = kept.collect();
        let changes = std::mem::take(&mut self.pending);
        for (window, from) in changes.moved {
            if let Some(to) = self.window_workspace(window).filter(|to| *to != from) {
                events.push(WmEvent::WindowMoved {
                    window,
                    from_workspace: from,
                    to_workspace: to,
                });
            }
        }
        for (id, before) in changes.fullscreen {
            if self.containers.contains_key(&id) && self.fullscreen_mode(id) != before {
                events.push(WmEvent::ContainerChanged {
                    node: id,
                    change: ContainerChange::FullscreenMode,
                });
            }
        }
        for ws in changes.dirty_layout {
            self.relayout_workspace(ws, events);
        }
        self.passes |= changes.lifts;
        self.settle_layouts();
        self.refresh_tiled_drag();
        self.tell_new_workspaces(events);
        self.tell_urgent_workspaces(events);
    }

    /// Tell about the workspaces that are new, each before anything else that is said about it.
    pub(crate) fn tell_new_workspaces(&mut self, events: &mut Vec<WmEvent>) {
        self.told_workspaces
            .retain(|ws| self.workspaces.contains_key(ws));
        for (&workspace, ws) in &self.workspaces {
            if !self.told_workspaces.insert(workspace) {
                continue;
            }
            let first = events.iter().position(|event| {
                matches!(event,
                    WmEvent::WorkspaceChanged { workspace: w, .. }
                    | WmEvent::WorkspaceRenamed { workspace: w, .. }
                    | WmEvent::WorkspaceMoved { workspace: w, .. } if *w == workspace)
            });
            let name = ws.name.clone();
            events.insert(
                first.unwrap_or(events.len()),
                WmEvent::WorkspaceCreated { workspace, name },
            );
        }
    }

    /// Sway's `workspace_detect_urgent`, for all workspaces at once.
    fn tell_urgent_workspaces(&mut self, events: &mut Vec<WmEvent>) {
        let now: BTreeSet<WorkspaceId> = (self.workspaces.keys().copied())
            .filter(|ws| self.is_workspace_urgent(*ws))
            .collect();
        if now == self.urgent_workspaces {
            return;
        }
        let changed = now.symmetric_difference(&self.urgent_workspaces);
        events.extend(
            // One that went away has its `empty` event.
            changed
                .filter(|ws| self.workspaces.contains_key(ws))
                .map(|ws| WmEvent::WorkspaceUrgent { workspace: *ws }),
        );
        self.urgent_workspaces = now;
    }
}
