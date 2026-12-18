use poise_math::Rect;
use serde::{Deserialize, Serialize};

use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::layout::LayoutEngineKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutMode {
    SplitH,
    SplitV,
    Tabbed,
    Stacked,
}

impl LayoutMode {
    #[must_use]
    pub const fn sway_name(self) -> &'static str {
        match self {
            Self::SplitH => "splith",
            Self::SplitV => "splitv",
            Self::Tabbed => "tabbed",
            Self::Stacked => "stacked",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Output {
    pub id: OutputId,
    pub name: String,
    pub rect: Rect,
    pub usable_area: Rect,
    pub scale: f32,
    pub active_workspace: WorkspaceId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    pub num: Option<i32>,
    pub output: Option<OutputId>,
    pub root: NodeId,
    pub floating: Vec<NodeId>,
    pub focus_history: Vec<NodeId>,
    pub layout_engine: LayoutEngineKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowMeta {
    pub window: WindowId,
    pub title: String,
    pub app_id: String,
    pub floating: bool,
    pub fullscreen: bool,
    pub floating_rect: Rect,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ContainerKind {
    Branch {
        layout: LayoutMode,
        children: Vec<NodeId>,
        active_child: Option<NodeId>,
    },
    Leaf(WindowMeta),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Container {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub workspace: WorkspaceId,
    pub kind: ContainerKind,
    pub weight: f32,
    pub rect: Rect,
    pub marks: Vec<String>,
}

impl Container {
    #[must_use]
    pub fn is_leaf(&self) -> bool {
        matches!(self.kind, ContainerKind::Leaf(_))
    }

    #[must_use]
    pub fn as_leaf(&self) -> Option<&WindowMeta> {
        match &self.kind {
            ContainerKind::Leaf(meta) => Some(meta),
            ContainerKind::Branch { .. } => None,
        }
    }

    #[must_use]
    pub fn as_leaf_mut(&mut self) -> Option<&mut WindowMeta> {
        match &mut self.kind {
            ContainerKind::Leaf(meta) => Some(meta),
            ContainerKind::Branch { .. } => None,
        }
    }

    #[must_use]
    pub fn children(&self) -> &[NodeId] {
        match &self.kind {
            ContainerKind::Branch { children, .. } => children,
            ContainerKind::Leaf(_) => &[],
        }
    }

    #[must_use]
    pub fn layout_mode(&self) -> Option<LayoutMode> {
        match &self.kind {
            ContainerKind::Branch { layout, .. } => Some(*layout),
            ContainerKind::Leaf(_) => None,
        }
    }
}
