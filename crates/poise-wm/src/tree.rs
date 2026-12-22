use std::collections::BTreeMap;

use poise_desktop::Rim;
use poise_math::{Oklch, Rect, Size};
use serde::{Deserialize, Serialize};

use crate::command::Direction;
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
    /// What each layout engine keeps between arranges (sizes, order, a viewport). Empty for a
    /// workspace that never left the manual tree, so its serialized form is as before.
    #[serde(default, skip_serializing_if = "EngineState::is_default")]
    pub engine_state: EngineState,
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

/// What an agent says it is doing in a window, read from its [`AgentAnnotation`]. How that looks
/// is the shell's business (`poise_ai::presence`); the look never sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Working,
    /// Waits for a person to approve something.
    NeedsApproval,
    Done,
    /// Failed or blocked.
    Error,
    /// Watches, or an annotation without a known status.
    Observing,
}

impl AgentStatus {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "working" | "running" | "in_progress" | "busy" | "active" => Some(Self::Working),
            "needs_approval" | "approval" | "waiting" | "pending" | "review" => {
                Some(Self::NeedsApproval)
            }
            "done" | "complete" | "completed" | "ready" | "success" | "ok" | "checked" => {
                Some(Self::Done)
            }
            "error" | "failed" | "fail" | "blocked" => Some(Self::Error),
            "observing" | "watching" | "inspecting" | "peek" => Some(Self::Observing),
            _ => None,
        }
    }

    /// `None` without an annotation; an annotation without a known status is `Observing`.
    #[must_use]
    pub fn from_annotation(annotation: &AgentAnnotation) -> Option<Self> {
        if annotation.is_empty() {
            return None;
        }
        annotation
            .status
            .as_deref()
            .and_then(Self::parse)
            .or(Some(Self::Observing))
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::NeedsApproval => "needs_approval",
            Self::Done => "done",
            Self::Error => "error",
            Self::Observing => "observing",
        }
    }

    /// Whether how it looks changes over time.
    #[must_use]
    pub const fn is_animated(self) -> bool {
        matches!(self, Self::Working | Self::Observing)
    }
}

/// How a status looks: the shell's colours, here until the shell has a crate (step 6).
impl AgentStatus {
    /// Breathing in `[0, 1]` at `now_ms`; `0.5` for a status that does not breathe.
    #[must_use]
    pub fn breath_phase(self, now_ms: u64) -> f32 {
        let period_secs = match self {
            Self::Working => 2.4_f32,
            Self::Observing => 3.2_f32,
            _ => return 0.5,
        };
        let t = (now_ms as f32) / 1000.0;
        ((t * std::f32::consts::TAU / period_secs).sin() * 0.5 + 0.5).clamp(0.0, 1.0)
    }

    /// Colour of the border and the halo.
    #[must_use]
    pub fn border_oklch(self, now_ms: u64) -> Oklch {
        match self {
            Self::Working => {
                let p = self.breath_phase(now_ms);
                Oklch::new(0.68 + 0.16 * p, 0.13 + 0.05 * p, 195.0, 1.0)
            }
            Self::NeedsApproval => Oklch::new(0.82, 0.17, 74.0, 1.0),
            Self::Done => Oklch::new(0.76, 0.16, 152.0, 1.0),
            Self::Error => Oklch::new(0.67, 0.21, 25.0, 1.0),
            Self::Observing => {
                let p = self.breath_phase(now_ms);
                Oklch::new(0.70 + 0.08 * p, 0.12 + 0.03 * p, 275.0, 1.0)
            }
        }
    }

    /// Colour of the dot in the badge and in a title slot.
    #[must_use]
    pub fn dot_oklch(self, now_ms: u64) -> Oklch {
        let base = self.border_oklch(now_ms);
        Oklch::new(
            (base.l + 0.08).min(0.94),
            (base.c + 0.02).min(0.24),
            base.h,
            1.0,
        )
    }

    /// sRGB tint of the badge's glass.
    #[must_use]
    pub const fn glass_fill(self) -> [u8; 3] {
        match self {
            Self::Working => [0x0d, 0x22, 0x2b],
            Self::NeedsApproval => [0x2c, 0x20, 0x0d],
            Self::Done => [0x0e, 0x26, 0x1b],
            Self::Error => [0x2c, 0x11, 0x16],
            Self::Observing => [0x19, 0x17, 0x30],
        }
    }

    /// A line on the frame that stands out, for what needs a person.
    #[must_use]
    pub fn contrast_rim(self) -> Option<Rim> {
        let rim = |color, thickness, highlight| {
            Some(Rim {
                color,
                thickness,
                highlight,
            })
        };
        match self {
            Self::NeedsApproval => rim(Oklch::new(0.92, 0.15, 82.0, 0.96), 2.2, 0.34),
            Self::Error => rim(Oklch::new(0.78, 0.20, 22.0, 0.90), 1.8, 0.24),
            _ => None,
        }
    }

    /// How far the halo reaches out, and how strong it is, at `now_ms`.
    #[must_use]
    pub fn halo_extent(self, now_ms: u64) -> (f32, f32) {
        let phase = self.breath_phase(now_ms);
        match self {
            Self::Working => (2.5 + 1.5 * phase, 0.30 + 0.24 * phase),
            Self::NeedsApproval => (3.5, 0.52),
            Self::Done => (2.5, 0.38),
            Self::Error => (3.2, 0.50),
            Self::Observing => (2.0 + 0.8 * phase, 0.26 + 0.12 * phase),
        }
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
    /// Asked for attention while it was not focused (sway `view_is_urgent`). Focusing it clears it.
    #[serde(default)]
    pub urgent: bool,
    /// How much smaller or larger the window is shown than its layout rect, around the rect's
    /// center (`poise_window_scale`). The client is not told: it keeps its size and its output's
    /// scale, stays live, and Sway IPC reports the layout rect.
    #[serde(default = "unit_scale", skip_serializing_if = "is_unit_scale")]
    pub view_scale: f32,
}

/// Bounds of [`WindowMeta::view_scale`].
pub const VIEW_SCALE_RANGE: (f32, f32) = (0.1, 4.0);

const fn unit_scale() -> f32 {
    1.0
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference
fn is_unit_scale(scale: &f32) -> bool {
    (*scale - 1.0).abs() < f32::EPSILON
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

/// Sway `hide_edge_borders [--i3] none|vertical|horizontal|both|smart|smart_no_gaps`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HideEdgeBorders {
    #[default]
    None,
    Vertical,
    Horizontal,
    Both,
    Smart,
    SmartNoGaps,
}

impl HideEdgeBorders {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" | "off" => Some(Self::None),
            "vertical" => Some(Self::Vertical),
            "horizontal" => Some(Self::Horizontal),
            "both" => Some(Self::Both),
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

/// Live input device metadata exposed via Sway IPC `get_inputs` and `get_seats`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputDeviceInfo {
    pub identifier: String,
    pub name: String,
    /// Sway input type: `"keyboard"`, `"pointer"`, `"touchpad"`, `"touch"`, `"switch"`, etc.
    pub input_type: String,
    pub vendor: u32,
    pub product: u32,
    pub repeat_delay: Option<i32>,
    pub repeat_rate: Option<i32>,
    pub natural_scroll: Option<bool>,
    pub accel_profile: Option<String>,
    pub pointer_accel: Option<f64>,
    pub tap: Option<bool>,
    pub dwt: Option<bool>,
    pub middle_emulation: Option<bool>,
    pub click_method: Option<String>,
    pub scroll_factor: Option<f64>,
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

    /// Structural equality excluding monotonic `focus_seq` so focus-order updates alone do not
    /// trigger redundant timeline checkpoints or diffs.
    #[must_use]
    pub fn structural_eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.parent == other.parent
            && self.workspace == other.workspace
            && self.kind == other.kind
            && self.width_fraction == other.width_fraction
            && self.height_fraction == other.height_fraction
            && self.rect == other.rect
            && self.marks == other.marks
            && self.floating == other.floating
            && self.floating_rect == other.floating_rect
            && self.scratchpad_area == other.scratchpad_area
            && self.sticky == other.sticky
            && self.fullscreen == other.fullscreen
            && self.prev_split_layout == other.prev_split_layout
    }
}
