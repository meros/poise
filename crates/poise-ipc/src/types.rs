//! What sway's IPC says of outputs, workspaces, windows and inputs, as JSON.

use poise_math::Rect;
use poise_wm::InputDeviceInfo;
use poise_wm::{
    ClosedWindow, ClosedWorkspace, Container, ContainerContext, ContainerKind, LayoutMode, NodeId,
    Output, OutputId, ShownBorder, WmState, Workspace, WorkspaceId,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl From<Rect> for IpcRect {
    fn from(r: Rect) -> Self {
        let (x, y, width, height) = r.to_i32_rounded();
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandReply {
    pub success: bool,
    /// Set on errors only, as in sway: whether the command itself was invalid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Poise's own: what of a command that succeeded has no effect, and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

impl From<poise_wm::CommandOutcome> for CommandReply {
    fn from(outcome: poise_wm::CommandOutcome) -> Self {
        let error = outcome.result.err();
        Self {
            success: error.is_none(),
            parse_error: error.as_ref().map(poise_wm::CommandError::ends_list),
            error: error.map(|e| e.to_string()),
            warning: outcome.warning,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeReply {
    pub success: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcOutputMode {
    pub width: i32,
    pub height: i32,
    pub refresh: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcOutput {
    pub id: u64,
    pub name: String,
    pub make: String,
    pub model: String,
    pub serial: String,
    pub active: bool,
    pub dpms: bool,
    pub power: bool,
    pub primary: bool,
    pub focused: bool,
    pub scale: f32,
    pub transform: String,
    pub subpixel_hinting: String,
    pub current_workspace: Option<String>,
    pub current_mode: IpcOutputMode,
    pub modes: Vec<IpcOutputMode>,
    pub rect: IpcRect,
    #[serde(default)]
    pub adaptive_sync_status: String,
    #[serde(default)]
    pub non_desktop: bool,
}

/// What clients read of an answer to `GET_WORKSPACES`, which has all of [`IpcTreeNode`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcWorkspace {
    pub id: u64,
    pub num: i32,
    pub name: String,
    pub visible: bool,
    pub focused: bool,
    pub urgent: bool,
    pub output: String,
    pub rect: IpcRect,
}

/// Sway-compatible `GET_TREE` node (deserializes cleanly with `swayipc::Node`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcTreeNode {
    pub id: u64,
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub node_type: String,
    pub border: String,
    pub current_border_width: i32,
    pub layout: String,
    pub orientation: String,
    pub percent: Option<f64>,
    pub rect: IpcRect,
    pub window_rect: IpcRect,
    pub deco_rect: IpcRect,
    pub geometry: IpcRect,
    pub urgent: bool,
    pub sticky: bool,
    pub marks: Vec<String>,
    pub focused: bool,
    pub focus: Vec<u64>,
    pub nodes: Vec<IpcTreeNode>,
    pub floating_nodes: Vec<IpcTreeNode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub representation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreign_toplevel_identifier: Option<String>,
    /// `on` or `always` for a window that is kept out of screen sharing (`poise_private`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poise_private: Option<String>,
    /// Whether it keeps the screen awake now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inhibit_idle: Option<bool>,
    /// What could make it do so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_inhibitors: Option<IpcIdleInhibitors>,
    /// X11 properties of `xwayland` windows (Sway: absent for Wayland-native windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_properties: Option<IpcWindowProperties>,
    pub fullscreen_mode: u8,
    /// `user_on` or `auto_off` (containers only), as Sway reports it.
    #[serde(default)]
    pub floating: Option<String>,
    /// `fresh` for containers that belong to the scratchpad, `none` for others.
    #[serde(default)]
    pub scratchpad_state: Option<String>,
    /// The workspace on screen (output nodes only): Waybar finds the window title with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_workspace: Option<String>,
    /// Workspace number (workspace nodes only), as Sway reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num: Option<i32>,
    /// Output name (workspace nodes only), as Sway reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

/// Sway `idle_inhibitors` of a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcIdleInhibitors {
    /// What `inhibit_idle` set: `focus`, `fullscreen`, `open`, `visible` or `none`.
    pub user: String,
    /// `enabled` while its app asks that the screen stay on, else `none`.
    pub application: String,
}

impl Default for IpcIdleInhibitors {
    fn default() -> Self {
        Self {
            user: "none".to_string(),
            application: "none".to_string(),
        }
    }
}

/// Sway `window_properties` of an X11 (`xwayland`) window.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcWindowProperties {
    pub class: String,
    pub instance: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub human_readable: String,
    pub variant: String,
    /// Empty without a config file. The library swayipc takes no answer without this field.
    #[serde(default)]
    pub loaded_config_file_name: String,
    /// What this build can do beyond sway ([`crate::features`]). An answer without it, as sway's
    /// and that of an older Poise, promises nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub poise_features: Vec<String>,
}

/// The version of this build: the workspace's, from `Cargo.toml`.
impl Default for IpcVersion {
    fn default() -> Self {
        Self {
            major: env!("CARGO_PKG_VERSION_MAJOR").parse().unwrap_or(0),
            minor: env!("CARGO_PKG_VERSION_MINOR").parse().unwrap_or(0),
            patch: env!("CARGO_PKG_VERSION_PATCH").parse().unwrap_or(0),
            human_readable: concat!("poise ", env!("CARGO_PKG_VERSION")).to_string(),
            variant: "poise".to_string(),
            loaded_config_file_name: String::new(),
            poise_features: crate::features::features(),
        }
    }
}

/// What libinput does with a device, by sway's names. What the device does not have is left out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IpcLibinputConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_events: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tap: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tap_button_map: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tap_drag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tap_drag_lock: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accel_speed: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accel_profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub natural_scroll: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_handed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub click_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub middle_emulation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_button: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_button_lock: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dwt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dwtp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calibration_matrix: Option<[f32; 6]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotation_angle: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcInput {
    pub identifier: String,
    pub name: String,
    #[serde(rename = "type")]
    pub input_type: String,
    pub vendor: u32,
    pub product: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat_delay: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat_rate: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xkb_layout_names: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xkb_active_layout_index: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xkb_active_layout_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_factor: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub libinput: Option<IpcLibinputConfig>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcSeat {
    pub name: String,
    pub capabilities: i32,
    pub focus: i64,
    pub devices: Vec<IpcInput>,
}

#[must_use]
pub fn serialize_outputs(wm: &WmState) -> Vec<IpcOutput> {
    let mode_of = |m: &poise_wm::OutputModeInfo| IpcOutputMode {
        width: m.width as i32,
        height: m.height as i32,
        refresh: m.refresh_mhz as i32,
    };
    let mut out: Vec<IpcOutput> = wm
        .outputs
        .values()
        .map(|o| {
            let rect = IpcRect::from(o.rect);
            let (mw, mh) = if o.mode_size.0 > 0 && o.mode_size.1 > 0 {
                (o.mode_size.0 as i32, o.mode_size.1 as i32)
            } else {
                (rect.width, rect.height)
            };
            let current_mode = IpcOutputMode {
                width: mw,
                height: mh,
                refresh: o.refresh_mhz,
            };
            let modes = if o.modes.is_empty() {
                vec![current_mode.clone()]
            } else {
                o.modes.iter().map(mode_of).collect()
            };
            IpcOutput {
                id: output_ipc_id(o.id),
                name: o.name.clone(),
                make: o.make.clone(),
                model: o.model.clone(),
                serial: o.serial.clone(),
                active: true,
                dpms: o.power,
                power: o.power,
                primary: false,
                focused: wm.focused_output == Some(o.id),
                scale: o.scale,
                transform: o.transform.sway_name().to_string(),
                subpixel_hinting: "unknown".to_string(),
                current_workspace: wm
                    .workspaces
                    .get(&o.active_workspace)
                    .map(|w| w.name.clone()),
                current_mode,
                modes,
                rect,
                adaptive_sync_status: if o.adaptive_sync {
                    "enabled"
                } else {
                    "disabled"
                }
                .to_string(),
                non_desktop: false,
            }
        })
        .collect();
    out.extend(wm.disabled_outputs.iter().map(|d| IpcOutput {
        id: 0,
        name: d.name.clone(),
        make: d.make.clone(),
        model: d.model.clone(),
        serial: d.serial.clone(),
        active: false,
        dpms: false,
        power: false,
        primary: false,
        focused: false,
        scale: -1.0,
        transform: "normal".to_string(),
        subpixel_hinting: "unknown".to_string(),
        current_workspace: None,
        current_mode: IpcOutputMode {
            width: 0,
            height: 0,
            refresh: 0,
        },
        modes: d.modes.iter().map(mode_of).collect(),
        rect: IpcRect::default(),
        adaptive_sync_status: "disabled".to_string(),
        non_desktop: false,
    }));
    out
}

/// Every workspace as in the tree, but without its windows, as sway answers `GET_WORKSPACES`. Here
/// a workspace is `focused` also when one of its windows is.
#[must_use]
pub fn serialize_workspaces(wm: &WmState) -> Vec<IpcTreeNode> {
    let focused = wm.active_workspace_id();
    wm.workspaces
        .keys()
        .filter_map(|&id| {
            let mut node = workspace_without_windows(wm, id)?;
            node.focused = focused == Some(id);
            node.output.get_or_insert_with(|| "none".to_string());
            Some(node)
        })
        .collect()
}

/// Id of the pseudo output that holds the hidden scratchpad (the largest ids, as in Sway).
const SCRATCHPAD_OUTPUT_ID: u64 = i32::MAX as u64;
const SCRATCHPAD_WORKSPACE_ID: u64 = SCRATCHPAD_OUTPUT_ID - 1;

/// IPC id of a container. The root of a workspace stands for the workspace.
#[must_use]
pub fn node_ipc_id(wm: &WmState, id: NodeId) -> u64 {
    match wm.containers.get(&id) {
        Some(c)
            if wm
                .workspaces
                .get(&c.workspace)
                .is_some_and(|ws| ws.root == id) =>
        {
            workspace_ipc_id(c.workspace)
        }
        _ => container_ipc_id(id),
    }
}

const fn container_ipc_id(id: NodeId) -> u64 {
    id.raw() + 100_000
}

const fn workspace_ipc_id(id: WorkspaceId) -> u64 {
    id.raw() + 10_000
}

const fn output_ipc_id(id: OutputId) -> u64 {
    id.raw() + 1_000
}

const fn orientation(layout: LayoutMode) -> &'static str {
    match layout {
        LayoutMode::SplitV | LayoutMode::Stacked => "vertical",
        LayoutMode::SplitH | LayoutMode::Tabbed => "horizontal",
    }
}

impl IpcTreeNode {
    /// A node with the values that Sway gives to whatever does not apply.
    fn new(id: u64, node_type: &str, name: Option<String>, rect: IpcRect) -> Self {
        Self {
            id,
            name,
            node_type: node_type.to_string(),
            border: "none".to_string(),
            current_border_width: 0,
            layout: "splith".to_string(),
            orientation: "horizontal".to_string(),
            percent: None,
            rect,
            window_rect: IpcRect::default(),
            deco_rect: IpcRect::default(),
            geometry: IpcRect::default(),
            urgent: false,
            sticky: false,
            marks: Vec::new(),
            focused: false,
            focus: Vec::new(),
            nodes: Vec::new(),
            floating_nodes: Vec::new(),
            representation: None,
            app_id: None,
            pid: None,
            visible: None,
            shell: None,
            window_id: None,
            foreign_toplevel_identifier: None,
            poise_private: None,
            inhibit_idle: None,
            idle_inhibitors: None,
            window_properties: None,
            fullscreen_mode: 0,
            floating: None,
            scratchpad_state: None,
            current_workspace: None,
            num: None,
            output: None,
        }
    }
}

/// Short form of the tree at `id`, such as `H[foot T[firefox foot]]`.
fn representation(wm: &WmState, id: NodeId) -> String {
    let Some(c) = wm.containers.get(&id) else {
        return String::new();
    };
    match &c.kind {
        ContainerKind::Leaf(meta) if meta.app_id.is_empty() => meta.title.clone(),
        ContainerKind::Leaf(meta) => meta.app_id.clone(),
        ContainerKind::Branch { layout, children } => {
            let letter = match layout {
                LayoutMode::SplitH => 'H',
                LayoutMode::SplitV => 'V',
                LayoutMode::Tabbed => 'T',
                LayoutMode::Stacked => 'S',
            };
            let inside: Vec<String> = children.iter().map(|n| representation(wm, *n)).collect();
            format!("{letter}[{}]", inside.join(" "))
        }
    }
}

/// Containers of `ids`, most recently focused first.
fn focus_ids(wm: &WmState, ids: &[NodeId]) -> Vec<u64> {
    wm.focus_order(ids)
        .into_iter()
        .map(|id| node_ipc_id(wm, id))
        .collect()
}

#[must_use]
pub fn serialize_tree(wm: &WmState) -> IpcTreeNode {
    let bounds = wm
        .total_output_bounds()
        .map(IpcRect::from)
        .unwrap_or_default();
    let mut root = IpcTreeNode::new(1, "root", Some("root".to_string()), bounds);
    let mut outputs: Vec<_> = wm.outputs.values().collect();
    root.nodes.push(serialize_scratchpad(wm, bounds));
    root.nodes
        .extend(outputs.iter().map(|o| serialize_output(wm, o)));
    let last_focus = |o: &Output| {
        let ws = wm.workspaces.get(&o.active_workspace);
        let seq = ws.and_then(|ws| Some(wm.containers.get(&ws.root)?.focus_seq));
        (wm.focused_output == Some(o.id), seq)
    };
    outputs.sort_by_key(|o| std::cmp::Reverse(last_focus(o)));
    root.focus = outputs.iter().map(|o| output_ipc_id(o.id)).collect();
    root
}

/// The hidden part of the scratchpad, which Sway lists as a workspace on an output of its own.
fn serialize_scratchpad(wm: &WmState, bounds: IpcRect) -> IpcTreeNode {
    let name = Some("__i3_scratch".to_string());
    let mut workspace = IpcTreeNode::new(SCRATCHPAD_WORKSPACE_ID, "workspace", name, bounds);
    workspace.fullscreen_mode = 1;
    workspace.focus = wm
        .scratchpad
        .iter()
        .rev()
        .map(|id| node_ipc_id(wm, *id))
        .collect();
    workspace.floating_nodes = wm
        .scratchpad
        .iter()
        .filter(|id| wm.is_scratchpad_hidden(**id))
        .filter_map(|id| serialize_container(wm, *id))
        .collect();
    let name = Some("__i3".to_string());
    let mut output = IpcTreeNode::new(SCRATCHPAD_OUTPUT_ID, "output", name, bounds);
    output.layout = "output".to_string();
    output.focus = vec![SCRATCHPAD_WORKSPACE_ID];
    output.nodes = vec![workspace];
    output
}

fn serialize_output(wm: &WmState, out: &Output) -> IpcTreeNode {
    let ids = wm.workspaces_on_output(out.id);
    let name = Some(out.name.clone());
    let mut node = IpcTreeNode::new(output_ipc_id(out.id), "output", name, out.rect.into());
    node.layout = "output".to_string();
    node.orientation = "none".to_string();
    node.percent = Some(1.0);
    node.visible = Some(out.power);
    let shown = wm.workspaces.get(&out.active_workspace);
    node.current_workspace = shown.map(|ws| ws.name.clone());
    node.nodes = ids
        .iter()
        .filter_map(|id| serialize_workspace(wm, *id))
        .collect();
    let roots: Vec<NodeId> = ids
        .iter()
        .filter_map(|id| Some(wm.workspaces.get(id)?.root))
        .collect();
    node.focus = focus_ids(wm, &roots);
    // The visible workspace leads, also when it never had focus.
    let visible = workspace_ipc_id(out.active_workspace);
    node.focus.sort_by_key(|id| *id != visible);
    node
}

/// What a workspace says without its containers, as a hidden one.
fn describe_workspace(
    ws: &Workspace,
    layout: LayoutMode,
    area: Rect,
    output: Option<String>,
) -> IpcTreeNode {
    let name = Some(ws.name.clone());
    let mut node = IpcTreeNode::new(workspace_ipc_id(ws.id), "workspace", name, area.into());
    node.layout = layout.sway_name().to_string();
    node.orientation = orientation(layout).to_string();
    node.visible = Some(false);
    node.fullscreen_mode = 1;
    node.num = Some(ws.num.unwrap_or(-1));
    node.output = output;
    node
}

fn serialize_workspace(wm: &WmState, id: WorkspaceId) -> Option<IpcTreeNode> {
    let mut node = workspace_without_windows(wm, id)?;
    let ws = wm.workspaces.get(&id)?;
    let describe = |ids: &[NodeId]| -> Vec<IpcTreeNode> {
        ids.iter()
            .filter_map(|id| serialize_container(wm, *id))
            .collect()
    };
    node.nodes = describe(wm.containers.get(&ws.root)?.children());
    node.floating_nodes = describe(&ws.floating);
    Some(node)
}

fn workspace_without_windows(wm: &WmState, id: WorkspaceId) -> Option<IpcTreeNode> {
    let ws = wm.workspaces.get(&id)?;
    let root = wm.containers.get(&ws.root)?;
    let layout = root.layout_mode().unwrap_or(LayoutMode::SplitH);
    let output = ws.output.and_then(|o| wm.outputs.get(&o));
    let output_name = output.map(|o| o.name.clone());
    let mut node = describe_workspace(ws, layout, wm.workspace_area(id), output_name);
    node.focused = wm.active_workspace_id() == Some(id)
        && wm.focused_node.is_none_or(|focused| focused == ws.root);
    let children: Vec<NodeId> = root
        .children()
        .iter()
        .chain(&ws.floating)
        .copied()
        .collect();
    node.focus = focus_ids(wm, &children);
    node.representation = (!root.children().is_empty()).then(|| representation(wm, ws.root));
    node.visible = Some(output.is_some_and(|o| o.active_workspace == id));
    node.urgent = wm.is_workspace_urgent(id);
    Some(node)
}

/// What a container says without its children.
fn describe_container(c: &Container, context: &ContainerContext) -> IpcTreeNode {
    let rect = IpcRect::from(c.rect);
    let node_type = if c.floating { "floating_con" } else { "con" };
    let parent = context.parent_rect;
    let mut node = IpcTreeNode::new(container_ipc_id(c.id), node_type, None, rect);
    node.percent = (!parent.is_empty())
        .then(|| f64::from(c.rect.w / parent.w) * f64::from(c.rect.h / parent.h));
    node.deco_rect = context.deco_rect.map(IpcRect::from).unwrap_or_default();
    node.sticky = c.sticky;
    node.marks.clone_from(&c.marks);
    node.focused = context.focused;
    node.fullscreen_mode = c.fullscreen.sway_mode();
    node.floating = Some(if c.floating { "user_on" } else { "auto_off" }.to_string());
    let scratchpad_state = if context.in_scratchpad {
        "fresh"
    } else {
        "none"
    };
    node.scratchpad_state = Some(scratchpad_state.to_string());
    match &c.kind {
        ContainerKind::Branch { layout, .. } => {
            node.layout = layout.sway_name().to_string();
            node.orientation = orientation(*layout).to_string();
        }
        ContainerKind::Leaf(meta) => {
            // One that is gone keeps nothing awake. `serialize_container` tells of the others.
            node.inhibit_idle = Some(false);
            node.idle_inhibitors = Some(IpcIdleInhibitors::default());
            // As sway: a `title_format` is for the title bar, and the name is the app's own title.
            node.name = Some(meta.title.clone());
            node.layout = "none".to_string();
            node.orientation = "none".to_string();
            if context.border == ShownBorder::None {
                // As sway: `border none` keeps the thickness the border had.
                node.border = "none".to_string();
                node.current_border_width = context.border_thickness;
            } else {
                node.border = match context.border {
                    ShownBorder::Normal => "normal",
                    ShownBorder::Csd => "csd",
                    _ if context.border_width > 0 => "pixel",
                    _ => "none",
                }
                .to_string();
                node.current_border_width = context.border_width;
            }
            if context.title_bar > 0.0 {
                // As sway: the title bar is above the rect of a floating window.
                let (x, y) = (c.rect.x - parent.x, c.rect.y - parent.y);
                node.deco_rect = Rect::new(x, y, c.rect.w, context.title_bar).into();
                node.rect.y += node.deco_rect.height;
                node.rect.height -= node.deco_rect.height;
            }
            node.window_rect = IpcRect {
                x: 0,
                y: 0,
                ..node.rect
            };
            node.geometry = node.rect;
            node.app_id = meta.wayland_app_id().map(ToOwned::to_owned);
            node.pid = meta.pid;
            node.visible = Some(context.visible);
            node.shell = Some(meta.shell.sway_name().to_string());
            node.window_id = Some(meta.window.raw());
            node.foreign_toplevel_identifier = Some(meta.foreign_toplevel_id.clone());
            node.window_properties = meta.x11_class().map(|class| IpcWindowProperties {
                class: class.to_string(),
                // xwayland-satellite only forwards the WM_CLASS class (as the app_id).
                instance: class.to_string(),
                title: meta.title.clone(),
            });
        }
    }
    node
}

pub(crate) fn serialize_container(wm: &WmState, id: NodeId) -> Option<IpcTreeNode> {
    let c = wm.containers.get(&id)?;
    let mut node = describe_container(c, &wm.container_context(id)?);
    // The root of a workspace has the id of the workspace.
    node.id = node_ipc_id(wm, id);
    if let Some(meta) = c.as_leaf() {
        let private = wm.privacy_of(meta.window);
        node.poise_private = private.is_private().then(|| private.name().to_string());
        node.inhibit_idle = Some(wm.inhibits_idle(meta.window));
        let app = wm.idle_facts.apps.contains(&meta.window);
        node.idle_inhibitors = Some(IpcIdleInhibitors {
            user: meta.inhibit_idle.map_or("none", |m| m.name()).to_string(),
            application: if app { "enabled" } else { "none" }.to_string(),
        });
    }
    // A window that asks for attention, or a container with one inside (sway's ipc-json).
    node.urgent = wm.has_urgent(id);
    if let ContainerKind::Branch { children, .. } = &c.kind {
        // No name, as in sway: swayr takes a `con` with a name for a window.
        node.name = None;
        node.focus = focus_ids(wm, children);
        node.nodes = children
            .iter()
            .filter_map(|&child| serialize_container(wm, child))
            .collect();
    }
    Some(node)
}

fn on_off(v: bool) -> String {
    if v { "enabled" } else { "disabled" }.to_string()
}

/// An input device as sway's IPC describes it.
#[must_use]
pub fn serialize_input(dev: &InputDeviceInfo) -> IpcInput {
    let set = &dev.set;
    let keyboard = dev.input_type == "keyboard";
    let word = |on: Option<bool>| on.map(on_off);
    let libinput = IpcLibinputConfig {
        send_events: set.events.map(|e| e.as_str().to_string()),
        tap: word(set.tap),
        tap_button_map: set.tap_button_map.map(|m| m.as_str().to_string()),
        tap_drag: word(set.drag),
        tap_drag_lock: set.drag_lock.map(|l| l.as_str().to_string()),
        accel_speed: set.pointer_accel,
        accel_profile: set.accel_profile.map(|p| p.as_str().to_string()),
        natural_scroll: word(set.natural_scroll),
        left_handed: word(set.left_handed),
        click_method: set.click_method.map(|m| m.as_str().to_string()),
        middle_emulation: word(set.middle_emulation),
        scroll_method: set.scroll_method.map(|m| m.as_str().to_string()),
        scroll_button: set.scroll_button,
        scroll_button_lock: word(set.scroll_button_lock),
        dwt: word(set.dwt),
        dwtp: word(set.dwtp),
        calibration_matrix: set.calibration_matrix,
        rotation_angle: set.rotation_angle,
    };
    let active = dev.active_layout.min(dev.layouts.len().saturating_sub(1));
    IpcInput {
        identifier: dev.identifier.clone(),
        name: dev.name.clone(),
        input_type: dev.input_type.clone(),
        vendor: dev.vendor,
        product: dev.product,
        repeat_delay: set.repeat_delay,
        repeat_rate: set.repeat_rate,
        xkb_layout_names: keyboard.then(|| dev.layouts.clone()),
        xkb_active_layout_index: keyboard.then_some(active as i32),
        xkb_active_layout_name: dev.layouts.get(active).cloned(),
        scroll_factor: set.scroll_factor,
        libinput: (libinput != IpcLibinputConfig::default()).then_some(libinput),
    }
}

/// Serialize the active seat with real seat name, computed capability bitmask
/// (`1` = pointer, `2` = keyboard, `4` = touch), focused IPC container id, and live devices.
#[must_use]
pub fn serialize_seats(wm: &WmState) -> Vec<IpcSeat> {
    let devices: Vec<IpcInput> = wm.input_devices.iter().map(serialize_input).collect();
    let mut capabilities = 0i32;
    for dev in &devices {
        match dev.input_type.as_str() {
            "pointer" | "touchpad" | "tablet_tool" => capabilities |= 1,
            "keyboard" => capabilities |= 2,
            "touch" => capabilities |= 4,
            _ => {}
        }
    }
    let name = if wm.seat_name.is_empty() {
        "seat0".to_string()
    } else {
        wm.seat_name.clone()
    };
    vec![IpcSeat {
        name,
        capabilities,
        focus: wm.focused_node.map_or(0, |n| node_ipc_id(wm, n) as i64),
        devices,
    }]
}

/// Full IPC node of a container, as carried by Sway `window` events.
#[must_use]
pub fn container_node(wm: &WmState, node: NodeId) -> Option<IpcTreeNode> {
    serialize_container(wm, node)
}

/// Full IPC node of the container holding `window`, as carried by Sway `window` events.
#[must_use]
pub fn window_node(wm: &WmState, window: poise_wm::WindowId) -> Option<IpcTreeNode> {
    let node = *wm.window_to_node.get(&window)?;
    serialize_container(wm, node)
}

/// Full IPC node of workspace `ws`, as carried by Sway `workspace` events.
#[must_use]
pub fn workspace_node(wm: &WmState, ws: poise_wm::WorkspaceId) -> Option<IpcTreeNode> {
    serialize_workspace(wm, ws)
}

/// Full IPC node of a window that is gone, as carried by Sway `window` events (`close`).
#[must_use]
pub fn closed_window_node(last: &ClosedWindow) -> IpcTreeNode {
    describe_container(&last.container, &last.context)
}

/// Full IPC node of a workspace that is gone, as carried by Sway `workspace` events (`empty`).
#[must_use]
pub fn closed_workspace_node(last: &ClosedWorkspace) -> IpcTreeNode {
    describe_workspace(&last.workspace, last.layout, last.area, last.output.clone())
}

/// What the look draws for one window, as Sway reports it: the border and where the client draws
/// inside of the container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawnFrame {
    /// Width of the drawn border in whole pixels; 0 when there is none.
    pub border_width: i32,
    /// Where the client draws, relative to the container's `rect`, as Sway's `window_rect`.
    pub window_rect: IpcRect,
}

/// What is drawn for each window, by [`poise_wm::WindowId::raw`]. Where it has an entry, a tree
/// node reports it in place of the WM's own values: a rule or a status can widen the border that
/// the WM set, and the frame takes room inside of the container.
pub type DrawnFrames = std::collections::HashMap<u64, DrawnFrame>;

/// Put what is drawn into every window node of `node` and below it.
pub fn apply_drawn(node: &mut IpcTreeNode, drawn: &DrawnFrames) {
    if let Some(frame) = node.window_id.and_then(|id| drawn.get(&id)) {
        if frame.border_width > 0 {
            if node.border == "none" {
                node.border = "pixel".to_string();
            }
            node.current_border_width = frame.border_width;
        } else if node.border != "none" {
            if node.border == "pixel" {
                node.border = "none".to_string();
            }
            node.current_border_width = 0;
        }
        // A window with `border none` and nothing drawn keeps the thickness, as in sway.
        node.window_rect = frame.window_rect;
        if node.border == "normal" {
            node.window_rect.y -= node.deco_rect.height;
        }
    }
    for child in node.nodes.iter_mut().chain(node.floating_nodes.iter_mut()) {
        apply_drawn(child, drawn);
    }
}
