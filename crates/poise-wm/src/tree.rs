use std::collections::BTreeMap;

use poise_math::{Rect, Size};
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
    pub make: String,
    pub model: String,
    pub serial: String,
    pub rect: Rect,
    pub usable_area: Rect,
    pub scale: f32,
    pub refresh_mhz: i32,
    pub power: bool,
    pub active_workspace: WorkspaceId,
    /// Current mode in hardware pixels (before transform).
    #[serde(default)]
    pub mode_size: (u32, u32),
    /// Modes the output advertises (Sway IPC `get_outputs.modes`).
    #[serde(default)]
    pub modes: Vec<crate::output::OutputModeInfo>,
    #[serde(default)]
    pub transform: crate::output::OutputTransform,
    #[serde(default)]
    pub adaptive_sync: bool,
}

/// Distinguishes user-facing workspaces bound to physical outputs from virtual/offscreen
/// AI-agent workspaces with their own deterministic logical layout geometry.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceKind {
    /// Standard user workspace bound to a physical or virtual output.
    #[default]
    User,
    /// Sandboxed offscreen agent workspace decoupled from physical outputs.
    Agent { owner: String, logical_size: Size },
}

impl WorkspaceKind {
    #[must_use]
    pub const fn is_agent(&self) -> bool {
        matches!(self, Self::Agent { .. })
    }

    #[must_use]
    pub fn owner(&self) -> Option<&str> {
        match self {
            Self::Agent { owner, .. } => Some(owner.as_str()),
            Self::User => None,
        }
    }

    #[must_use]
    pub const fn logical_size(&self) -> Option<Size> {
        match self {
            Self::Agent { logical_size, .. } => Some(*logical_size),
            Self::User => None,
        }
    }

    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent { .. } => "agent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    pub num: Option<i32>,
    pub output: Option<OutputId>,
    #[serde(default)]
    pub kind: WorkspaceKind,
    pub root: NodeId,
    pub floating: Vec<NodeId>,
    pub focus_history: Vec<NodeId>,
    pub layout_engine: LayoutEngineKind,
}

/// Structured AI-agent metadata attached to a managed window (used by `poise-ai`
/// and upcoming M3 visual halos/badges).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentAnnotation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
}

impl AgentAnnotation {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.badge.is_none()
            && self.status.is_none()
            && self.owner.is_none()
            && self.tags.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowMeta {
    pub window: WindowId,
    pub title: String,
    pub app_id: String,
    pub pid: Option<i32>,
    pub foreign_toplevel_id: String,
    pub floating: bool,
    pub fullscreen: bool,
    pub sticky: bool,
    pub border_none: bool,
    pub title_format: Option<String>,
    pub floating_rect: Rect,
    #[serde(default)]
    pub annotation: AgentAnnotation,
    /// Which protocol the client speaks (`xdg_shell` or X11 through `xwayland`).
    #[serde(default)]
    pub shell: WindowShell,
}

impl WindowMeta {
    /// Sway `app_id`: only Wayland-native windows have one.
    #[must_use]
    pub fn wayland_app_id(&self) -> Option<&str> {
        (self.shell == WindowShell::XdgShell).then_some(self.app_id.as_str())
    }

    /// X11 `WM_CLASS` class: only `xwayland` windows have one. Under xwayland-satellite the class
    /// arrives as the xdg_toplevel `app_id`, so it is stored in `app_id` and exposed here.
    #[must_use]
    pub fn x11_class(&self) -> Option<&str> {
        (self.shell == WindowShell::Xwayland).then_some(self.app_id.as_str())
    }
}

/// Protocol a managed window comes from (Sway IPC `shell`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WindowShell {
    #[default]
    #[serde(rename = "xdg_shell")]
    XdgShell,
    #[serde(rename = "xwayland")]
    Xwayland,
}

impl WindowShell {
    #[must_use]
    pub const fn sway_name(self) -> &'static str {
        match self {
            Self::XdgShell => "xdg_shell",
            Self::Xwayland => "xwayland",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "xdg_shell" => Some(Self::XdgShell),
            "xwayland" => Some(Self::Xwayland),
            _ => None,
        }
    }
}

/// Sway criteria matching shared by `for_window [...]` rules and `[...] command` prefixes.
///
/// Follows Sway: `app_id` only matches Wayland-native windows and `class` only matches X11
/// windows; at least one of `app_id`, `class`, `title` or `shell` must be given.
#[must_use]
pub fn criteria_match(
    meta: &WindowMeta,
    app_id: Option<&str>,
    class: Option<&str>,
    title: Option<&str>,
    shell: Option<WindowShell>,
) -> bool {
    fn field_ok(value: Option<&str>, pat: Option<&str>) -> bool {
        match (pat, value) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(pat), Some(v)) => v == pat || v.contains(pat),
        }
    }
    let any = app_id.is_some() || class.is_some() || title.is_some() || shell.is_some();
    any && field_ok(meta.wayland_app_id(), app_id)
        && field_ok(meta.x11_class(), class)
        && field_ok(Some(meta.title.as_str()), title)
        && shell.is_none_or(|s| s == meta.shell)
}

/// Rule matched against newly opened or updated windows (`for_window [...]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRule {
    pub app_id: Option<String>,
    pub title: Option<String>,
    /// X11 `WM_CLASS` class (`for_window [class="Steam"]`).
    #[serde(default)]
    pub class: Option<String>,
    /// `for_window [shell="xwayland"]`.
    #[serde(default)]
    pub shell: Option<WindowShell>,
    pub floating: Option<bool>,
    pub sticky: Option<bool>,
    pub border_none: Option<bool>,
    pub title_format: Option<String>,
}

impl WindowRule {
    /// Whether this rule has any criteria at all (rules without one are dropped by the parser).
    #[must_use]
    pub fn has_criteria(&self) -> bool {
        self.app_id.is_some()
            || self.title.is_some()
            || self.class.is_some()
            || self.shell.is_some()
    }

    #[must_use]
    pub fn matches(&self, meta: &WindowMeta) -> bool {
        criteria_match(
            meta,
            self.app_id.as_deref(),
            self.class.as_deref(),
            self.title.as_deref(),
            self.shell,
        )
    }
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
