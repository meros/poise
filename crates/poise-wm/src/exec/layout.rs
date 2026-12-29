//! `split` and `layout`.

use poise_desktop::Side;

use super::{CommandResult, Target};
use crate::command::{CommandError, LayoutChoice, LayoutToggle, TreePart};
use crate::id::{NodeId, WorkspaceId};
use crate::state::WmState;
use crate::tree::{FullscreenMode, LayoutMode};

impl WmState {
    /// The side of the tiled window `id` that the next one opens at in the tree, when it is alone in
    /// its split.
    pub(crate) fn tree_opens_beside(&self, id: NodeId) -> Option<Side> {
        let parent = self.parent(id)?;
        if self.children(parent).len() != 1 {
            return None;
        }
        match self.layout_of(parent)? {
            LayoutMode::SplitH => Some(Side::Right),
            LayoutMode::SplitV => Some(Side::Bottom),
            LayoutMode::Tabbed | LayoutMode::Stacked => None,
        }
    }

    /// The user chose how `target` is split: looks show where the next window opens, when that is
    /// beside the window with the focus.
    fn split_chosen(&mut self, target: Target) {
        if let Some(id) = target.container
            && self.focused_node == Some(id)
            && self.opens_beside(id).is_some()
        {
            self.split_command_seq = self.split_command_seq.wrapping_add(1);
        }
    }

    /// Whether what `target` is in may change ([`Self::check_shown`]).
    fn check_around(&self, target: Target, what: TreePart) -> CommandResult {
        let around = match target.container {
            Some(id) => Some(self.parent(id).unwrap_or(id)),
            None => self.root_of(target.workspace),
        };
        around.map_or(Ok(()), |id| self.check_shown(id, what))
    }

    pub(super) fn split(&mut self, target: Target, layout: LayoutMode) -> CommandResult {
        self.check_around(target, TreePart::Splits)?;
        let Some(id) = target.container else {
            self.split_workspace(target.workspace, layout);
            return Ok(());
        };
        if self.is_scratchpad_hidden(id) && self.fullscreen_mode(id) != FullscreenMode::Global {
            return Err(CommandError::failed(
                "Cannot split a hidden scratchpad container",
            ));
        }
        // Like i3, an only child in a split changes that split instead of getting another one.
        if let Some(parent) = self.parent(id)
            && self.children(parent).len() == 1
            && self.layout_of(parent).is_some_and(LayoutMode::is_split)
        {
            self.set_layout(parent, layout);
        } else {
            self.wrap(id, layout);
        }
        self.split_chosen(target);
        Ok(())
    }

    fn split_workspace(&mut self, ws: WorkspaceId, layout: LayoutMode) {
        let Some(root) = self.root_of(ws) else {
            return;
        };
        match self.wrap_children(ws) {
            Some(middle) => {
                if self.focused_node == Some(root) {
                    self.raw_focus(middle);
                    self.focused_node = Some(middle);
                }
            }
            // Sway remembers the layout of an empty workspace also when it is no split.
            None => {
                let layout = self.layout_of(root);
                if let Some(c) = self.containers.get_mut(&root) {
                    c.prev_split_layout = layout;
                }
            }
        }
        self.set_layout(root, layout);
    }

    pub(super) fn split_toggle(&mut self, target: Target) -> CommandResult {
        let vertical_now =
            target.container.and_then(|id| self.parent_layout(id)) == Some(LayoutMode::SplitV);
        let layout = if vertical_now {
            LayoutMode::SplitH
        } else {
            LayoutMode::SplitV
        };
        self.split(target, layout)
    }

    pub(super) fn split_none(&mut self, target: Target) -> CommandResult {
        self.check_around(target, TreePart::Splits)?;
        let parent = target
            .container
            .and_then(|id| self.parent_container(id))
            .filter(|p| self.children(*p).len() == 1)
            .ok_or_else(|| {
                CommandError::failed("Can only flatten a child container with no siblings")
            })?;
        self.flatten(parent);
        Ok(())
    }

    pub(super) fn toggle_layout(&mut self, target: Target, toggle: &LayoutToggle) -> CommandResult {
        let portrait = self
            .workspaces
            .get(&target.workspace)
            .and_then(|w| self.outputs.get(&w.output?))
            .is_some_and(|o| o.rect.h > o.rect.w);
        let other_split = |now: LayoutMode, previous: Option<LayoutMode>| match now {
            LayoutMode::SplitH => LayoutMode::SplitV,
            LayoutMode::SplitV => LayoutMode::SplitH,
            _ => previous.unwrap_or(if portrait {
                LayoutMode::SplitV
            } else {
                LayoutMode::SplitH
            }),
        };
        self.change_layout(target, |now, previous| match toggle {
            LayoutToggle::Split => Some(other_split(now, previous)),
            LayoutToggle::All => Some(match now {
                LayoutMode::SplitH => LayoutMode::SplitV,
                LayoutMode::SplitV => LayoutMode::Stacked,
                LayoutMode::Stacked => LayoutMode::Tabbed,
                LayoutMode::Tabbed => LayoutMode::SplitH,
            }),
            LayoutToggle::Cycle(choices) => {
                let resolve = |choice: &LayoutChoice| match choice {
                    LayoutChoice::Split => other_split(now, previous),
                    LayoutChoice::Mode(mode) => *mode,
                };
                let current = choices.iter().position(|choice| match choice {
                    LayoutChoice::Split => now.is_split(),
                    LayoutChoice::Mode(mode) => *mode == now,
                });
                match current {
                    Some(_) if choices.len() == 1 => None,
                    Some(at) => choices.get((at + 1) % choices.len()).map(resolve),
                    None => choices.first().map(resolve),
                }
            }
        })
    }

    /// Change the layout that the target is in. `pick` gets the layout now and the last split
    /// layout, and returns the new one.
    pub(super) fn change_layout(
        &mut self,
        target: Target,
        pick: impl FnOnce(LayoutMode, Option<LayoutMode>) -> Option<LayoutMode>,
    ) -> CommandResult {
        let floating = target.container.filter(|id| self.is_floating_toplevel(*id));
        if floating.is_some_and(|id| self.is_window(id)) {
            return Err(CommandError::failed(
                "Unable to change layout of floating windows",
            ));
        }
        // A floating container has no parent, so like a workspace it changes its own layout.
        let mut branch =
            floating.or_else(|| target.container.and_then(|id| self.parent_container(id)));
        // Like i3, one of two nested containers around an only child goes away.
        let mut redundant = None;
        if let Some(inner) = branch
            && let [only] = *self.children(inner)
            && let Some(outer) = self.parent_container(inner)
            && self.children(outer).len() == 1
            // Out of something fullscreen in a flat layout, nobody sees the outer one.
            && self.has_titles(outer)
        {
            redundant = Some((inner, only));
            branch = Some(outer);
        }
        let Some(root) = self.root_of(target.workspace) else {
            return Ok(());
        };
        let container = &self.containers[&branch.unwrap_or(root)];
        let (Some(now), previous) = (container.layout_mode(), container.prev_split_layout) else {
            return Ok(());
        };
        let next = pick(now, previous);
        self.check_around(target, next.map_or(TreePart::Splits, TreePart::from))?;
        let next =
            next.ok_or_else(|| CommandError::invalid("There is no other layout to change to"))?;
        if let Some((inner, only)) = redundant {
            self.dissolve(inner, only);
        }
        if next == now {
            self.split_chosen(target);
            return Ok(());
        }
        let changed = match branch {
            Some(branch) => {
                self.remember_split(branch);
                branch
            }
            // Like i3, a container directly on the workspace gets a new one around it and its
            // siblings; the workspace keeps its layout.
            None if target.container.is_some() => {
                self.wrap_children(target.workspace).unwrap_or(root)
            }
            None => {
                self.remember_split(root);
                root
            }
        };
        self.set_layout(changed, next);
        self.split_chosen(target);
        Ok(())
    }

    /// Keep the split layout of `id` for `layout default` and `layout toggle split`.
    fn remember_split(&mut self, id: NodeId) {
        if let Some(c) = self.containers.get_mut(&id)
            && let Some(layout) = c.layout_mode().filter(|l| l.is_split())
        {
            c.prev_split_layout = Some(layout);
        }
    }
}
