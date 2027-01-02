//! Tree commands. Each acts on a [`Target`]: what is focused, or a container that criteria
//! selected. Running one on a selected container does not move focus to it.
//!
//! The commands follow sway 1.12; `docs/SWAY_PARITY.md` lists them and the deliberate
//! differences. They change the tree through [`crate::tree_ops`] only.

mod drop;
pub(crate) mod floating;
mod layout;
mod marks;
mod movement;
mod navigation;
mod resize;

pub use floating::{FLOATING_MIN, Grab};
pub use navigation::FocusWrapping;

use poise_types::{Border, Privacy, Setting};

use crate::command::{Beyond, CommandError, WmCommand};
use crate::id::{NodeId, WorkspaceId};
use crate::news::News;
use crate::state::{ContainerChange, WmEvent, WmState};

pub(crate) type CommandResult = Result<(), CommandError>;

/// What a command acts on.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Target {
    /// The container, or `None` when the workspace itself is meant.
    pub container: Option<NodeId>,
    pub workspace: WorkspaceId,
    /// Selected by criteria instead of being focused.
    pub selected: bool,
}

impl Target {
    fn container_or(self, error: &str) -> Result<NodeId, CommandError> {
        self.container.ok_or_else(|| CommandError::failed(error))
    }
}

impl WmState {
    /// The target of a command without criteria.
    fn focused_target(&self) -> Option<Target> {
        let workspace = self.active_workspace_id()?;
        let on_workspace = |n: &NodeId| self.workspace_of(*n) == Some(workspace);
        let node = self
            .focused_node
            .filter(on_workspace)
            .or_else(|| self.workspace_focus(workspace));
        Some(Target {
            container: node.filter(|n| !self.is_workspace_root(*n)),
            workspace,
            selected: false,
        })
    }

    fn selected_target(&self, node: NodeId) -> Option<Target> {
        Some(Target {
            container: Some(node).filter(|n| !self.is_workspace_root(*n)),
            workspace: self.workspace_of(node)?,
            selected: true,
        })
    }

    /// The container of `target`. For a workspace that is everything tiled on it, as one
    /// container, so that commands work at every level of the tree.
    fn container_or_group(&mut self, target: Target) -> Result<NodeId, CommandError> {
        target
            .container
            .or_else(|| self.tiled_group(target.workspace))
            .ok_or_else(|| CommandError::failed("The workspace is empty"))
    }

    /// Run a tree command on `selected`, or on what is focused. `WmState::run_command` has
    /// handled all other commands before this.
    pub(crate) fn run_tree_command(
        &mut self,
        cmd: WmCommand,
        selected: Option<NodeId>,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let target = match selected {
            Some(node) => self.selected_target(node),
            None => self.focused_target(),
        }
        .filter(|_| !self.outputs.is_empty())
        .ok_or_else(|| {
            CommandError::invalid("Can't run this command while there's no outputs connected.")
        })?;
        let group = match cmd {
            WmCommand::SetLayout(_) | WmCommand::LayoutDefault | WmCommand::LayoutToggle(_) => {
                self.group_seen(target)
            }
            _ => None,
        };
        let result = self.run_on_target(cmd, target, events);
        if let (Ok(()), Some(old)) = (&result, group)
            && let Some(new) = self.group_seen(target)
        {
            self.tell(target.workspace, News::Container { old, new }, events);
        }
        if let Err(CommandError::NotShown(why)) = result {
            self.tell(target.workspace, News::NotShown(why), events);
        }
        result
    }

    fn run_on_target(
        &mut self,
        cmd: WmCommand,
        target: Target,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        match cmd {
            WmCommand::Focus => self.focus_target(target, events),
            WmCommand::FocusWindow(window) => self.focus_window(window, events),
            WmCommand::FocusMark(mark) => {
                let node = self
                    .container_with_mark(&mark)
                    .ok_or_else(|| CommandError::Failed(format!("Mark '{mark}' not found")))?;
                self.focus_container(node, events);
                events.push(WmEvent::POINTER_FOLLOWS);
                Ok(())
            }
            WmCommand::FocusDirection(dir) => self.focus_direction(target, dir, true, events),
            WmCommand::FocusSibling { forward, descend } => {
                self.focus_sibling(target, forward, descend, events)
            }
            WmCommand::ActivateTab { container, child } => {
                self.activate_tab(container, child, events)
            }
            WmCommand::CycleTab { container, delta } => self.cycle_tab(container, delta, events),
            WmCommand::CloseWindow(window) => {
                if !self.window_to_node.contains_key(&window) {
                    return Err(CommandError::failed("No such window"));
                }
                events.push(WmEvent::WindowCloseRequested { window });
                Ok(())
            }
            WmCommand::FocusLayer(layer) => self.focus_layer(target, layer, events),
            WmCommand::FocusParent => self.focus_parent(target, events),
            WmCommand::FocusChild => self.focus_child(target, events),
            WmCommand::Split(orientation) => self.split(target, orientation.layout()),
            WmCommand::SplitToggle => self.split_toggle(target),
            WmCommand::SplitNone => self.split_none(target),
            WmCommand::SetLayout(mode) => self.change_layout(target, |_, _| Some(mode)),
            WmCommand::LayoutDefault => self.change_layout(target, |_, previous| previous),
            WmCommand::LayoutToggle(toggle) => self.toggle_layout(target, &toggle),
            WmCommand::MoveDirection(dir) => {
                self.move_direction(target, dir, 10.0, Beyond::Output, events)
            }
            WmCommand::MoveDirectionBy {
                direction,
                px,
                beyond,
            } => self.move_direction(target, direction, px, beyond, events),
            WmCommand::MovePosition {
                target: position,
                absolute,
            } => self.move_position(target, position, absolute, events),
            WmCommand::MoveToWorkspace(name) => {
                self.move_to_workspace(target, &name, false, events)
            }
            WmCommand::MoveToWorkspaceNumber(name) => {
                self.move_to_workspace(target, &name, true, events)
            }
            WmCommand::MoveToOutput(name) => self.move_to_output(target, &name, events),
            WmCommand::MoveToMark(mark) => self.move_to_mark(target, &mark, events),
            WmCommand::MoveToScratchpad => self.move_to_scratchpad(target, events),
            WmCommand::ToggleScratchpad => self.scratchpad_show(target, events),
            WmCommand::ToggleFloating => self.float_target(target, None, events),
            WmCommand::SetFloating(on) => self.float_target(target, Some(on), events),
            WmCommand::SetFullscreen { enable, global } => {
                self.fullscreen_target(target, enable, global, events)
            }
            WmCommand::SetMaximised(on) => self.maximise_target(target, on),
            WmCommand::ToggleSticky => self.sticky_target(target, None),
            WmCommand::SetSticky(on) => self.sticky_target(target, Some(on)),
            // Sway's `cmd_urgent` acts on a window, never on a container of them.
            WmCommand::SetUrgent(on) => {
                let window = target
                    .container
                    .and_then(|id| Some(self.containers.get(&id)?.as_leaf()?.window));
                // As in sway.
                let window =
                    window.ok_or_else(|| CommandError::invalid("Only views can be urgent"))?;
                self.mark_urgent(window, on, events);
                Ok(())
            }
            WmCommand::SetBorder { border, width } => self.edit_window(target, |meta| {
                meta.border = Some(border);
                meta.border_width = width.or(meta.border_width);
            }),
            WmCommand::ToggleBorder => self.edit_window(target, |meta| {
                meta.border = (meta.border != Some(Border::None)).then_some(Border::None);
            }),
            WmCommand::SetOpacity(adjust) => {
                let now = self.first_window(target).map_or(1.0, |meta| meta.opacity);
                let next = adjust.apply(now);
                // As in sway, which refuses it too.
                if !(-1e-4..=1.0 + 1e-4).contains(&next) {
                    return Err(CommandError::failed(format!(
                        "opacity would be {next}: must be 0 to 1, keeping {now}"
                    )));
                }
                self.edit_window(target, |meta| meta.opacity = next.clamp(0.0, 1.0))
            }
            WmCommand::SetWindowDim(amount) => {
                self.edit_window(target, |meta| meta.dim_inactive = Some(amount))
            }
            WmCommand::SetInhibitIdle(mode) => {
                // As in sway, not for all that is in a container.
                let leaf = |id: NodeId| self.containers.get(&id)?.as_leaf();
                let Some(window) = target.container.and_then(leaf).map(|meta| meta.window) else {
                    return Err(CommandError::Invalid(
                        "Only views can have idle inhibitors".to_string(),
                    ));
                };
                self.edit_window(target, |meta| meta.inhibit_idle = mode)?;
                // It may be out of sight, where no layout changes.
                events.push(WmEvent::WindowMetadataChanged { window });
                Ok(())
            }
            WmCommand::SetPrivate(private) => {
                let now = self.first_window(target).map(|meta| meta.private);
                let next = private.unwrap_or(match now.unwrap_or_default() {
                    Privacy::Off => Privacy::On,
                    Privacy::On | Privacy::Always => Privacy::Off,
                });
                self.edit_window(target, |meta| meta.private = next)?;
                // It may be in the scratchpad, where no layout changes.
                let nodes = self.target_nodes(target);
                let windows = nodes
                    .iter()
                    .filter_map(|id| self.containers.get(id)?.as_leaf());
                events.extend(windows.map(|m| WmEvent::WindowMetadataChanged { window: m.window }));
                Ok(())
            }
            WmCommand::Set(setting) => match *setting {
                Setting::CornerRadius(radius) => {
                    self.edit_window(target, |meta| meta.corner_radius = Some(radius))
                }
                other => Err(CommandError::Invalid(format!(
                    "`{}` is not a setting of one window",
                    other.name()
                ))),
            },
            WmCommand::SetTitleFormat(format) => {
                // `%title` alone is what a window shows without one.
                let format = (format != "%title").then_some(format);
                self.edit_window(target, |meta| meta.title_format.clone_from(&format))?;
                let nodes = self.target_nodes(target);
                let windows = nodes
                    .iter()
                    .filter_map(|id| self.containers.get(id)?.as_leaf());
                events.extend(windows.map(|m| WmEvent::WindowTitleChanged { window: m.window }));
                Ok(())
            }
            WmCommand::SetWindowBlur(on) => {
                let default_on = self.default_blur_enabled;
                let on = on.unwrap_or_else(|| {
                    !self
                        .first_window(target)
                        .and_then(|meta| meta.blur)
                        .unwrap_or(default_on)
                });
                self.edit_window(target, |meta| meta.blur = Some(on))
            }
            WmCommand::SetWindowShadows(on) => {
                let default_on = self.default_shadows_enabled;
                let on = on.unwrap_or_else(|| {
                    !self
                        .first_window(target)
                        .and_then(|meta| meta.shadows)
                        .unwrap_or(default_on)
                });
                self.edit_window(target, |meta| meta.shadows = Some(on))
            }
            WmCommand::SetWindowScale(adjust) => {
                let (min, max) = crate::tree::VIEW_SCALE_RANGE;
                self.edit_window(target, |meta| {
                    meta.view_scale = adjust.apply(meta.view_scale).clamp(min, max);
                })
            }
            WmCommand::SetWindowZoom(change) => self.zoom_window(target, change),
            WmCommand::SwapContainer(with) => self.swap_with(target, &with, events),
            WmCommand::DropWindow { window, to } => self.drop_window(window, to, events),
            WmCommand::Resize { edge, amount, or } => self.resize(target, edge, amount, or),
            WmCommand::ResizeSet { width, height } => self.resize_set(target, width, height),
            WmCommand::Mark { mark, add, toggle } => self.mark(target, &mark, add, toggle, events),
            WmCommand::Unmark(mark) => {
                self.unmark(target, mark.as_deref(), events);
                Ok(())
            }
            WmCommand::KillFocused => {
                self.kill(target, events);
                Ok(())
            }
            other => Err(CommandError::Invalid(format!(
                "Not a tree command: {other:?}"
            ))),
        }
    }

    /// Tell IPC clients that `node` changed. Only containers that are windows have events in
    /// sway, with a few exceptions that callers handle.
    fn announce(&self, node: NodeId, change: ContainerChange, events: &mut Vec<WmEvent>) {
        events.push(WmEvent::ContainerChanged { node, change });
    }

    pub(crate) fn announce_window(
        &self,
        node: NodeId,
        change: ContainerChange,
        events: &mut Vec<WmEvent>,
    ) {
        if self.is_window(node) {
            self.announce(node, change, events);
        }
    }
}
