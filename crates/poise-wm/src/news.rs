//! What a command did that the screen does not say by itself, in a few words for a panel to show for
//! a moment: the IPC event `poise_news` (docs/PANELS.md).
//!
//! Every such message comes from here, so that a panel needs one place for all of them. What stays
//! wrong until somebody acts, and what waits for an answer, is not news: Poise draws that itself.

use std::borrow::Cow;

use crate::command::{Asked, NotShown};
use crate::exec::Target;
use crate::id::WorkspaceId;
use crate::layout::LayoutEngineKind;
use crate::state::{WmEvent, WmState};
use crate::tree::LayoutMode;

/// One message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum News {
    /// `poise_engine` chose a layout for the workspace. `old` is `new` when it had it already.
    Layout {
        old: WorkspaceLayout,
        new: WorkspaceLayout,
    },
    /// `layout ...` chose how a container of the tree shows its windows.
    Container { old: LayoutMode, new: LayoutMode },
    /// Nothing changed, as the layout of the workspace does not show what the command is about.
    NotShown(NotShown),
}

/// What `poise_engine` can choose: a layout for the tiles, or a floating desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceLayout {
    Tiles(LayoutEngineKind),
    Floating,
}

impl News {
    /// What it is about. A panel can know a topic and say more than [`Self::text`].
    #[must_use]
    pub const fn topic(self) -> &'static str {
        match self {
            Self::Layout { .. } | Self::Container { .. } | Self::NotShown(_) => "layout",
        }
    }

    /// A few words that stand alone, in those of docs/LAYOUTS.md.
    #[must_use]
    pub fn text(self) -> Cow<'static, str> {
        match self {
            Self::Layout { new, .. } => new.label().into(),
            Self::Container { new, .. } => match new {
                LayoutMode::Tabbed => "Tabbed",
                LayoutMode::Stacked => "Stacked",
                LayoutMode::SplitH => "Side by side",
                LayoutMode::SplitV => "One above the other",
            }
            .into(),
            Self::NotShown(NotShown { asked, layout }) => {
                let here = WorkspaceLayout::Tiles(layout).label();
                match asked {
                    Asked::Tabs | Asked::Stacks | Asked::Splits => {
                        format!("No {} in {here}", asked.name()).into()
                    }
                    Asked::Groups => "No larger group".into(),
                    Asked::Word(_) => format!("Not in {here}").into(),
                }
            }
        }
    }

    /// Whether the command did what it says. If not, the text says why nothing happened.
    #[must_use]
    pub const fn done(self) -> bool {
        match self {
            Self::Layout { .. } | Self::Container { .. } => true,
            Self::NotShown(_) => false,
        }
    }
}

impl WorkspaceLayout {
    const fn label(self) -> &'static str {
        match self {
            Self::Tiles(LayoutEngineKind::ManualTree) => "Manual",
            Self::Tiles(LayoutEngineKind::Dwindle) => "Dwindle",
            Self::Tiles(LayoutEngineKind::MasterStack) => "Master-stack",
            Self::Tiles(LayoutEngineKind::Scrolling) => "Scrolling",
            Self::Floating => "Floating desktop",
        }
    }

    /// The word for it after `poise_engine`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Tiles(kind) => kind.name(),
            Self::Floating => "floating",
        }
    }
}

impl WmState {
    /// How `ws` is laid out, as `poise_engine` says it.
    #[must_use]
    pub fn layout_shown(&self, ws: WorkspaceId) -> WorkspaceLayout {
        match self.workspaces.get(&ws) {
            Some(ws) if ws.floats => WorkspaceLayout::Floating,
            Some(ws) => WorkspaceLayout::Tiles(ws.layout_engine),
            None => WorkspaceLayout::Tiles(LayoutEngineKind::default()),
        }
    }

    pub(crate) fn tell(&self, workspace: WorkspaceId, news: News, events: &mut Vec<WmEvent>) {
        events.push(WmEvent::News {
            workspace,
            news,
            by_binding: self.active_binding_trigger.is_some(),
        });
    }

    /// `ws` had the layout `old` before a command that chose one.
    pub(crate) fn tell_layout(
        &self,
        ws: WorkspaceId,
        old: WorkspaceLayout,
        events: &mut Vec<WmEvent>,
    ) {
        let new = self.layout_shown(ws);
        self.tell(ws, News::Layout { old, new }, events);
    }

    /// How the windows around `target` are shown, when the tree is what one sees there.
    pub(crate) fn group_seen(&self, target: Target) -> Option<LayoutMode> {
        match target.container {
            Some(id) if !self.has_titles(id) => None,
            Some(id) if self.is_floating_toplevel(id) => self.layout_of(id),
            Some(id) => self.layout_of(self.parent(id)?),
            None if !self.is_tree_seen(target.workspace) => None,
            None => self.layout_of(self.root_of(target.workspace)?),
        }
    }
}

/// Take back the news among `events` from `start` on: nobody asked for what a rule does.
pub(crate) fn unasked(events: &mut Vec<WmEvent>, start: usize) {
    let mut at = 0;
    events.retain(|event| {
        at += 1;
        at <= start || !matches!(event, WmEvent::News { .. })
    });
}
