use std::collections::BTreeMap;

use poise_math::{Rect, Size};
use serde::{Deserialize, Serialize};

use crate::command::Direction;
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
    /// Whether children are laid out along the axis of `dir` (tabs run left to right, stacks top
    /// to bottom).
    #[must_use]
    pub const fn is_parallel_to(self, dir: Direction) -> bool {
        self.is_horizontal() == dir.is_horizontal()
    }

    /// The split layout that runs along `dir`.
    #[must_use]
    pub const fn along(dir: Direction) -> Self {
        if dir.is_horizontal() {
            Self::SplitH
        } else {
            Self::SplitV
        }
    }

    #[must_use]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::SplitH | Self::Tabbed)
    }

    #[must_use]
    pub const fn is_split(self) -> bool {
        matches!(self, Self::SplitH | Self::SplitV)
    }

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
    /// Floating containers, bottom to top. Each one is the root of its own small tree.
    pub floating: Vec<NodeId>,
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
    pub border_none: bool,
    pub title_format: Option<String>,
    #[serde(default)]
    pub annotation: AgentAnnotation,
    /// Which protocol the client speaks (`xdg_shell` or X11 through `xwayland`).
    #[serde(default)]
    pub shell: WindowShell,
    /// The window this one is a dialog of (`xdg_toplevel.set_parent`).
    #[serde(default)]
    pub transient_for: Option<WindowId>,
    /// Per-window backdrop blur override (`None` inherits global `appearance.blur.enabled`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blur: Option<bool>,
    /// Per-window drop shadow override (`None` inherits global `appearance.shadow.enabled`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadows: Option<bool>,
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

/// Rule matched against newly opened or updated windows (`for_window [...]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRule {
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    /// X11 `WM_CLASS` class (`for_window [class="Steam"]`).
    #[serde(default)]
    pub class: Option<String>,
    /// `for_window [shell="xwayland"]`.
    #[serde(default)]
    pub shell: Option<WindowShell>,
    /// Full Sway criteria (`[app_id="..." con_mark="..." floating pid=...]`). When present,
    /// matching uses the full criteria engine instead of only the legacy fields above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<crate::criteria::WindowCriteria>,
    #[serde(default)]
    pub floating: Option<bool>,
    #[serde(default)]
    pub sticky: Option<bool>,
    #[serde(default)]
    pub border_none: Option<bool>,
    #[serde(default)]
    pub title_format: Option<String>,
    /// Arbitrary Sway command sequence to dispatch on matching windows (`,` / `;` separated).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

impl WindowRule {
    /// Whether this rule has any criteria at all (rules without one are dropped by the parser).
    #[must_use]
    pub fn has_criteria(&self) -> bool {
        self.criteria.is_some()
            || self.app_id.is_some()
            || self.title.is_some()
            || self.class.is_some()
            || self.shell.is_some()
    }

    #[must_use]
    pub fn matches(&self, meta: &WindowMeta) -> bool {
        crate::criteria::criteria_match(
            meta,
            self.app_id.as_deref(),
            self.class.as_deref(),
            self.title.as_deref(),
            self.shell,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[expect(
    clippy::large_enum_variant,
    reason = "nearly all containers are windows"
)]
pub enum ContainerKind {
    Branch {
        layout: LayoutMode,
        children: Vec<NodeId>,
    },
    Leaf(WindowMeta),
}

/// Fullscreen state of a container (Sway IPC `fullscreen_mode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FullscreenMode {
    #[default]
    None,
    /// Covers the output of its workspace.
    Workspace,
    /// Covers every output.
    Global,
}

impl FullscreenMode {
    #[must_use]
    pub const fn is_fullscreen(self) -> bool {
        !matches!(self, Self::None)
    }

    #[must_use]
    pub const fn sway_mode(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Workspace => 1,
            Self::Global => 2,
        }
    }
}

/// A node of the container tree: a window (leaf) or a split/tabbed/stacked container (branch).
///
/// Every workspace owns one root branch, which stands for the workspace itself: its children are
/// what Sway calls the workspace's tiling list and its layout is the workspace layout. Links and
/// flags are only changed by the primitives in [`crate::tree_ops`], which keep them consistent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Container {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub workspace: WorkspaceId,
    pub kind: ContainerKind,
    /// Share of the parent's width. `0` means "new": layout gives it the average share.
    pub width_fraction: f32,
    /// Share of the parent's height. `0` means "new": layout gives it the average share.
    pub height_fraction: f32,
    pub rect: Rect,
    pub marks: Vec<String>,
    /// This container itself floats (it is in its workspace's floating list or the scratchpad).
    /// For "floats, or is inside something that floats" use [`crate::WmState::is_floating`].
    pub floating: bool,
    pub floating_rect: Rect,
    /// For scratchpad containers: the output that `floating_rect` was last placed on. Showing it
    /// on another output scales the position accordingly.
    pub scratchpad_area: Rect,
    pub sticky: bool,
    pub fullscreen: FullscreenMode,
    /// Position in the focus stack: the larger, the more recently focused; `0` is never.
    pub focus_seq: u64,
    /// Split layout to return to with `layout default` / `layout toggle split`.
    pub prev_split_layout: Option<LayoutMode>,
}

impl Container {
    fn new(id: NodeId, workspace: WorkspaceId, kind: ContainerKind) -> Self {
        Self {
            id,
            parent: None,
            workspace,
            kind,
            width_fraction: 0.0,
            height_fraction: 0.0,
            rect: Rect::ZERO,
            marks: Vec::new(),
            floating: false,
            floating_rect: Rect::ZERO,
            scratchpad_area: Rect::ZERO,
            sticky: false,
            fullscreen: FullscreenMode::None,
            focus_seq: 0,
            prev_split_layout: None,
        }
    }

    #[must_use]
    pub fn new_branch(id: NodeId, workspace: WorkspaceId, layout: LayoutMode) -> Self {
        Self::new(
            id,
            workspace,
            ContainerKind::Branch {
                layout,
                children: Vec::new(),
            },
        )
    }

    #[must_use]
    pub fn new_leaf(id: NodeId, workspace: WorkspaceId, meta: WindowMeta) -> Self {
        Self::new(id, workspace, ContainerKind::Leaf(meta))
    }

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
