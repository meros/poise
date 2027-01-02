//! The parts of the tree: outputs, workspaces, containers, and what is known about a window.

use std::collections::BTreeMap;

use poise_math::Rect;
use poise_shell::DecorationWish;
use poise_types::{Border, InhibitIdle, Privacy};
use serde::{Deserialize, Serialize};

use crate::command::Direction;
use crate::gaps::OwnGaps;
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::layout::{EngineState, LayoutEngineKind};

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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    pub num: Option<i32>,
    pub output: Option<OutputId>,
    pub root: NodeId,
    /// Floating containers, bottom to top. Each one is the root of its own small tree.
    pub floating: Vec<NodeId>,
    pub layout_engine: LayoutEngineKind,
    /// What each layout engine keeps between arranges (sizes, order, a viewport). Empty for a
    /// workspace that never left the manual tree, so its serialized form is as before.
    #[serde(default, skip_serializing_if = "EngineState::is_default")]
    pub engine_state: EngineState,
    /// Windows open floating here (`poise_engine floating`). Tiles that are here stay tiles, laid
    /// out by `layout_engine`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub floats: bool,
    /// What `gaps ... current` set here.
    #[serde(default, skip_serializing_if = "OwnGaps::is_empty")]
    pub gaps: OwnGaps,
    /// What the overview calls it (`poise_workspace_title`), instead of its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Why a container floats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloatReason {
    /// The user or a rule said so, or it is a dialog. It floats wherever it goes.
    #[default]
    Asked,
    /// Its workspace is a floating desktop ([`Workspace::floats`]). Elsewhere it is a tile.
    Desktop,
}

impl FloatReason {
    fn is_asked(&self) -> bool {
        *self == Self::Asked
    }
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
    /// What the user's rule says of the frame (`border`); `None` without a rule.
    #[serde(flatten, with = "border_rule")]
    pub border: Option<Border>,
    /// `title_format`, without markup. [`Self::formatted_title`] is what it makes.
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
    /// Asked for attention while it was not focused (sway `view_is_urgent`). Focusing it clears it.
    #[serde(default)]
    pub urgent: bool,
    /// While it is urgent: larger than that of every window that asked before it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub urgent_order: u64,
    /// How much smaller or larger the window is shown than its layout rect, around the rect's
    /// center (`poise_window_scale`). The client keeps its size, and draws at the scale it is shown
    /// at (`WindowPlan::shown_scale`). It stays live, and Sway IPC reports the layout rect.
    #[serde(default = "unit_scale", skip_serializing_if = "is_unit_scale")]
    pub view_scale: f32,
    /// How large the window is shown in its place (`poise_window_zoom`): its app gets as much more or
    /// less room. `None` leaves that to the layout. [`crate::WmState`]'s `zoom_of` is what counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom: Option<f32>,
    /// `border pixel <n>`; `None` is the width of the other windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_width: Option<f32>,
    /// `corner_radius <n>` for this window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corner_radius: Option<f32>,
    /// `dim_inactive <n>`: how much this window is dimmed without focus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim_inactive: Option<f32>,
    /// `opacity <n>`: 1 is as the app draws it.
    #[serde(default = "unit_scale", skip_serializing_if = "is_unit_scale")]
    pub opacity: f32,
    /// `poise_private`. [`crate::WmState::privacy_of`] counts the windows it is a dialog of too.
    #[serde(default, skip_serializing_if = "Privacy::is_off")]
    pub private: Privacy,
    /// `inhibit_idle`; `None` is `none`. [`crate::WmState::keeps_awake`] is what comes of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inhibit_idle: Option<InhibitIdle>,
    /// What its app asks for with `xdg-decoration`. A copy of what the engine knows, so it is in
    /// no session, and undo leaves it.
    #[serde(skip)]
    pub decoration: DecorationWish,
}

/// [`WindowMeta::border`] in a session. An older Poise writes and reads only `border_none`.
mod border_rule {
    use poise_types::Border;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Stored {
        #[serde(default)]
        border_none: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        border: Option<Border>,
    }

    #[allow(clippy::ref_option, clippy::trivially_copy_pass_by_ref)] // serde passes a reference
    pub fn serialize<S: Serializer>(border: &Option<Border>, s: S) -> Result<S::Ok, S::Error> {
        Stored {
            border_none: *border == Some(Border::None),
            border: border.filter(|b| *b != Border::None),
        }
        .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Border>, D::Error> {
        let stored = Stored::deserialize(d)?;
        Ok(stored.border.or(stored.border_none.then_some(Border::None)))
    }
}

/// Bounds of [`WindowMeta::view_scale`].
pub const VIEW_SCALE_RANGE: (f32, f32) = (0.1, 4.0);

/// Bounds of [`WindowMeta::zoom`].
pub const ZOOM_RANGE: (f32, f32) = (0.25, 3.0);

const fn unit_scale() -> f32 {
    1.0
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference
const fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference
fn is_unit_scale(scale: &f32) -> bool {
    (*scale - 1.0).abs() < f32::EPSILON
}

impl WindowMeta {
    /// Take over from `now` what is not the layout's: what the app says of itself, whether it
    /// wants attention, that it is private, and that it keeps the screen awake.
    pub(crate) fn keep_facts(&mut self, now: &Self) {
        *self = Self {
            border: self.border,
            title_format: self.title_format.take(),
            annotation: std::mem::take(&mut self.annotation),
            blur: self.blur,
            shadows: self.shadows,
            view_scale: self.view_scale,
            zoom: self.zoom,
            border_width: self.border_width,
            corner_radius: self.corner_radius,
            dim_inactive: self.dim_inactive,
            opacity: self.opacity,
            ..now.clone()
        };
    }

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

/// Pre-compiled regex cache attached to [`WindowRule`]. Excluded from equality and serde.
#[doc(hidden)]
#[derive(Debug, Clone, Default)]
pub struct CompiledRulePatterns {
    app_id: Option<crate::criteria::CachedPattern>,
    class: Option<crate::criteria::CachedPattern>,
    title: Option<crate::criteria::CachedPattern>,
}

impl PartialEq for CompiledRulePatterns {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for CompiledRulePatterns {}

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
    #[doc(hidden)]
    #[serde(skip)]
    pub compiled: CompiledRulePatterns,
}

impl WindowRule {
    /// Pre-compile all regex patterns on this rule (and its full criteria, if present).
    pub fn precompile(&mut self) {
        self.compiled.app_id = self
            .app_id
            .as_deref()
            .map(crate::criteria::CachedPattern::compile);
        self.compiled.class = self
            .class
            .as_deref()
            .map(crate::criteria::CachedPattern::compile);
        self.compiled.title = self
            .title
            .as_deref()
            .map(crate::criteria::CachedPattern::compile);
        if let Some(criteria) = &mut self.criteria {
            criteria.precompile();
        }
    }

    #[must_use]
    pub fn matches(&self, meta: &WindowMeta) -> bool {
        let ok = |pattern: Option<&str>,
                  cached: Option<&crate::criteria::CachedPattern>,
                  value: Option<&str>| {
            pattern.is_none_or(|p| {
                value.is_some_and(|v| crate::criteria::pattern_matches_cached(p, cached, v))
            })
        };
        (self.app_id.is_some()
            || self.class.is_some()
            || self.title.is_some()
            || self.shell.is_some())
            && ok(
                self.app_id.as_deref(),
                self.compiled.app_id.as_ref(),
                meta.wayland_app_id(),
            )
            && ok(
                self.class.as_deref(),
                self.compiled.class.as_ref(),
                meta.x11_class(),
            )
            && ok(
                self.title.as_deref(),
                self.compiled.title.as_ref(),
                Some(&meta.title),
            )
            && self.shell.is_none_or(|s| s == meta.shell)
    }
}

/// Sway `assign [criteria] [→] [number] <workspace>` rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowAssignRule {
    pub criteria: crate::criteria::WindowCriteria,
    pub workspace: String,
    #[serde(default)]
    pub by_number: bool,
}

impl WindowAssignRule {
    pub fn precompile(&mut self) {
        self.criteria.precompile();
    }
}

/// Sway `smart_gaps on|off|inverse_outer`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmartGaps {
    #[default]
    Off,
    On,
    InverseOuter,
}

impl SmartGaps {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "no" | "false" | "0" | "disable" => Some(Self::Off),
            "on" | "yes" | "true" | "1" | "enable" => Some(Self::On),
            "inverse_outer" => Some(Self::InverseOuter),
            _ => None,
        }
    }
}

/// Sway `smart_borders on|no_gaps|off`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmartBorders {
    #[default]
    Off,
    On,
    NoGaps,
}

impl SmartBorders {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "no" | "false" | "0" | "disable" => Some(Self::Off),
            "on" | "yes" | "true" | "1" | "enable" => Some(Self::On),
            "no_gaps" => Some(Self::NoGaps),
            _ => None,
        }
    }
}

/// Sway `hide_edge_borders none|smart|smart_no_gaps`. Poise does not hide single edges.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HideEdgeBorders {
    #[default]
    None,
    Smart,
    SmartNoGaps,
}

impl HideEdgeBorders {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" | "off" => Some(Self::None),
            "smart" => Some(Self::Smart),
            "smart_no_gaps" => Some(Self::SmartNoGaps),
            _ => None,
        }
    }
}

/// Real binding trigger metadata reported in Sway IPC `binding` events (`nop <payload>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingEventInfo {
    pub event_state_mask: Vec<String>,
    pub input_code: u32,
    pub symbol: Option<String>,
    pub input_type: String,
}

impl BindingEventInfo {
    #[must_use]
    pub fn keyboard(
        event_state_mask: Vec<String>,
        input_code: u32,
        symbol: Option<String>,
    ) -> Self {
        Self {
            event_state_mask,
            input_code,
            symbol,
            input_type: "keyboard".to_string(),
        }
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
    /// Why it floats, if it does.
    #[serde(default, skip_serializing_if = "FloatReason::is_asked")]
    pub float_reason: FloatReason,
    /// Where its content floats, without a border or a title bar
    /// ([`crate::WmState::floating_place`] has them). It stays the same while the window is
    /// maximised or fullscreen.
    pub floating_rect: Rect,
    /// It floats, and fills the space that the panels leave.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub maximised: bool,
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
            float_reason: FloatReason::Asked,
            floating_rect: Rect::ZERO,
            maximised: false,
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

    /// Structural equality excluding monotonic `focus_seq` so focus-order updates alone do not
    /// trigger redundant checkpoints or diffs.
    #[must_use]
    pub fn structural_eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.parent == other.parent
            && self.workspace == other.workspace
            && self.kind == other.kind
            && self.width_fraction == other.width_fraction
            && self.height_fraction == other.height_fraction
            && self.rect.approx_eq(other.rect, 0.05)
            && self.marks == other.marks
            && self.floating == other.floating
            && self.float_reason == other.float_reason
            && self.maximised == other.maximised
            && self.floating_rect.approx_eq(other.floating_rect, 0.05)
            && self.scratchpad_area == other.scratchpad_area
            && self.sticky == other.sticky
            && self.fullscreen == other.fullscreen
            && self.prev_split_layout == other.prev_split_layout
    }
}
