use poise_math::Rect;
use poise_wm::{Container, ContainerKind, LayoutMode, NodeId, WmState};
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
}

impl From<Result<(), poise_wm::CommandError>> for CommandReply {
    fn from(result: Result<(), poise_wm::CommandError>) -> Self {
        let error = result.err();
        Self {
            success: error.is_none(),
            parse_error: error.as_ref().map(poise_wm::CommandError::ends_list),
            error: error.map(|e| e.to_string()),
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
    /// X11 properties of `xwayland` windows (Sway: absent for Wayland-native windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_properties: Option<IpcWindowProperties>,
    pub fullscreen_mode: u8,
    /// Workspace number (workspace nodes only), as Sway reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num: Option<i32>,
    /// Output name (workspace nodes only), as Sway reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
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
}

impl Default for IpcVersion {
    fn default() -> Self {
        Self {
            major: 0,
            minor: 2,
            patch: 0,
            human_readable: "poise 0.2.0".to_string(),
            variant: "poise".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcInput {
    pub identifier: String,
    pub name: String,
    #[serde(rename = "type")]
    pub input_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xkb_layout_names: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xkb_active_layout_index: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xkb_active_layout_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
                id: o.id.raw(),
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

#[must_use]
pub fn serialize_workspaces(wm: &WmState) -> Vec<IpcWorkspace> {
    let focused_ws = wm.active_workspace_id();
    wm.workspaces
        .values()
        .map(|ws| {
            let output_name = ws
                .output
                .and_then(|oid| wm.outputs.get(&oid))
                .map_or_else(|| "none".to_string(), |o| o.name.clone());
            let visible = ws
                .output
                .and_then(|oid| wm.outputs.get(&oid))
                .is_some_and(|o| o.active_workspace == ws.id);
            IpcWorkspace {
                id: ws.id.raw(),
                num: ws.num.unwrap_or(-1),
                name: ws.name.clone(),
                visible,
                focused: focused_ws == Some(ws.id),
                urgent: false,
                output: output_name,
                rect: IpcRect::from(wm.workspace_area(ws.id)),
            }
        })
        .collect()
}

#[must_use]
pub fn serialize_tree(wm: &WmState) -> IpcTreeNode {
    let mut output_nodes = Vec::new();
    let mut output_focus = Vec::new();
    for out in wm.outputs.values() {
        let mut ws_nodes = Vec::new();
        let mut ws_focus = Vec::new();
        for ws in wm.workspaces.values().filter(|w| w.output == Some(out.id)) {
            let root = wm.containers.get(&ws.root);
            let layout_mode = root
                .and_then(Container::layout_mode)
                .unwrap_or(LayoutMode::SplitH);
            let layout = layout_mode.sway_name().to_string();
            let orientation = match layout_mode {
                LayoutMode::SplitV | LayoutMode::Stacked => "vertical",
                LayoutMode::SplitH | LayoutMode::Tabbed => "horizontal",
            }
            .to_string();
            let tiled_children: Vec<IpcTreeNode> = root
                .map(|r| {
                    r.children()
                        .iter()
                        .filter_map(|&cid| serialize_container(wm, cid))
                        .collect()
                })
                .unwrap_or_default();
            let floating_children: Vec<IpcTreeNode> = ws
                .floating
                .iter()
                .filter_map(|&fid| serialize_container(wm, fid))
                .collect();
            let ws_ipc_id = ws.id.raw() + 10_000;
            let focus_ids: Vec<u64> = ws
                .focus_history
                .iter()
                .rev()
                .map(|nid| nid.raw() + 100_000)
                .collect();
            let rect = IpcRect::from(wm.workspace_area(ws.id));

            ws_nodes.push(IpcTreeNode {
                id: ws_ipc_id,
                name: Some(ws.name.clone()),
                node_type: "workspace".to_string(),
                border: "none".to_string(),
                current_border_width: 0,
                layout,
                orientation,
                percent: None,
                rect,
                window_rect: IpcRect::default(),
                deco_rect: IpcRect::default(),
                geometry: IpcRect::default(),
                urgent: false,
                sticky: false,
                marks: Vec::new(),
                focused: wm.active_workspace_id() == Some(ws.id) && wm.focused_node.is_none(),
                focus: focus_ids,
                nodes: tiled_children,
                floating_nodes: floating_children,
                representation: None,
                app_id: None,
                pid: None,
                visible: Some(out.active_workspace == ws.id),
                shell: None,
                window_id: None,
                foreign_toplevel_identifier: None,
                window_properties: None,
                fullscreen_mode: 0,
                num: Some(ws.num.unwrap_or(-1)),
                output: Some(out.name.clone()),
            });
            if out.active_workspace == ws.id {
                ws_focus.insert(0, ws_ipc_id);
            } else {
                ws_focus.push(ws_ipc_id);
            }
        }

        let out_ipc_id = out.id.raw() + 1_000;
        let out_rect = IpcRect::from(out.rect);
        output_nodes.push(IpcTreeNode {
            id: out_ipc_id,
            name: Some(out.name.clone()),
            node_type: "output".to_string(),
            border: "none".to_string(),
            current_border_width: 0,
            layout: "output".to_string(),
            orientation: "none".to_string(),
            percent: Some(1.0),
            rect: out_rect,
            window_rect: IpcRect::default(),
            deco_rect: IpcRect::default(),
            geometry: IpcRect::default(),
            urgent: false,
            sticky: false,
            marks: Vec::new(),
            focused: false,
            focus: ws_focus,
            nodes: ws_nodes,
            floating_nodes: Vec::new(),
            representation: None,
            app_id: None,
            pid: None,
            visible: Some(out.power),
            shell: None,
            window_id: None,
            foreign_toplevel_identifier: None,
            window_properties: None,
            fullscreen_mode: 0,
            num: None,
            output: None,
        });
        if wm.focused_output == Some(out.id) {
            output_focus.insert(0, out_ipc_id);
        } else {
            output_focus.push(out_ipc_id);
        }
    }

    IpcTreeNode {
        id: 1,
        name: Some("root".to_string()),
        node_type: "root".to_string(),
        border: "none".to_string(),
        current_border_width: 0,
        layout: "splith".to_string(),
        orientation: "horizontal".to_string(),
        percent: None,
        rect: IpcRect::default(),
        window_rect: IpcRect::default(),
        deco_rect: IpcRect::default(),
        geometry: IpcRect::default(),
        urgent: false,
        sticky: false,
        marks: Vec::new(),
        focused: false,
        focus: output_focus,
        nodes: output_nodes,
        floating_nodes: Vec::new(),
        representation: None,
        app_id: None,
        pid: None,
        visible: None,
        shell: None,
        window_id: None,
        foreign_toplevel_identifier: None,
        window_properties: None,
        fullscreen_mode: 0,
        num: None,
        output: None,
    }
}

pub(crate) fn serialize_container(wm: &WmState, id: NodeId) -> Option<IpcTreeNode> {
    let c = wm.containers.get(&id)?;
    let focused = wm.focused_node == Some(id);
    let rect = IpcRect::from(c.rect);
    match &c.kind {
        ContainerKind::Branch {
            layout,
            children,
            active_child,
        } => {
            let mut focus = Vec::new();
            if let Some(ac) = active_child {
                focus.push(ac.raw() + 100_000);
            }
            for &cid in children {
                if Some(cid) != *active_child {
                    focus.push(cid.raw() + 100_000);
                }
            }
            Some(IpcTreeNode {
                id: id.raw() + 100_000,
                name: None,
                node_type: "con".to_string(),
                border: "none".to_string(),
                current_border_width: 0,
                layout: layout.sway_name().to_string(),
                orientation: match layout {
                    LayoutMode::SplitV | LayoutMode::Stacked => "vertical",
                    LayoutMode::SplitH | LayoutMode::Tabbed => "horizontal",
                }
                .to_string(),
                percent: Some(f64::from(c.weight)),
                rect,
                window_rect: IpcRect::default(),
                deco_rect: wm
                    .deco_rect_for_node(id)
                    .map(IpcRect::from)
                    .unwrap_or_default(),
                geometry: IpcRect::default(),
                urgent: false,
                sticky: false,
                marks: c.marks.clone(),
                focused,
                focus,
                nodes: children
                    .iter()
                    .filter_map(|&cid| serialize_container(wm, cid))
                    .collect(),
                floating_nodes: Vec::new(),
                representation: None,
                app_id: None,
                pid: None,
                visible: None,
                shell: None,
                window_id: None,
                foreign_toplevel_identifier: None,
                window_properties: None,
                fullscreen_mode: 0,
                num: None,
                output: None,
            })
        }
        ContainerKind::Leaf(meta) => {
            let visible = wm.is_window_visible(meta.window);
            Some(IpcTreeNode {
                id: id.raw() + 100_000,
                name: Some(
                    meta.title_format
                        .clone()
                        .unwrap_or_else(|| meta.title.clone()),
                ),
                node_type: if meta.floating {
                    "floating_con".to_string()
                } else {
                    "con".to_string()
                },
                border: if meta.border_none {
                    "none".to_string()
                } else {
                    "pixel".to_string()
                },
                current_border_width: i32::from(!meta.border_none),
                layout: "none".to_string(),
                orientation: "none".to_string(),
                percent: Some(f64::from(c.weight)),
                rect,
                window_rect: IpcRect {
                    x: 0,
                    y: 0,
                    width: rect.width,
                    height: rect.height,
                },
                deco_rect: wm
                    .deco_rect_for_node(id)
                    .map(IpcRect::from)
                    .unwrap_or_default(),
                geometry: rect,
                urgent: false,
                sticky: meta.sticky,
                marks: c.marks.clone(),
                focused,
                focus: Vec::new(),
                nodes: Vec::new(),
                floating_nodes: Vec::new(),
                representation: None,
                app_id: meta.wayland_app_id().map(ToOwned::to_owned),
                pid: meta.pid,
                visible: Some(visible),
                shell: Some(meta.shell.sway_name().to_string()),
                window_id: Some(meta.window.raw()),
                foreign_toplevel_identifier: Some(meta.foreign_toplevel_id.clone()),
                window_properties: meta.x11_class().map(|class| IpcWindowProperties {
                    class: class.to_string(),
                    // xwayland-satellite only forwards the WM_CLASS class (as the app_id).
                    instance: class.to_string(),
                    title: meta.title.clone(),
                }),
                fullscreen_mode: u8::from(meta.fullscreen),
                num: None,
                output: None,
            })
        }
    }
}

#[must_use]
pub fn default_inputs(xkb_layouts: &[String], active_layout: usize) -> Vec<IpcInput> {
    let active = xkb_layouts
        .get(active_layout)
        .or_else(|| xkb_layouts.first())
        .cloned();
    vec![
        IpcInput {
            identifier: "1:1:poise-keyboard".to_string(),
            name: "Poise Keyboard".to_string(),
            input_type: "keyboard".to_string(),
            xkb_layout_names: Some(xkb_layouts.to_vec()),
            xkb_active_layout_index: Some(
                active_layout.min(xkb_layouts.len().saturating_sub(1)) as i32
            ),
            xkb_active_layout_name: active,
        },
        IpcInput {
            identifier: "2:1:poise-pointer".to_string(),
            name: "Poise Pointer".to_string(),
            input_type: "pointer".to_string(),
            xkb_layout_names: None,
            xkb_active_layout_index: None,
            xkb_active_layout_name: None,
        },
    ]
}

#[must_use]
pub fn default_seats(wm: &WmState, xkb_layouts: &[String], active_layout: usize) -> Vec<IpcSeat> {
    vec![IpcSeat {
        name: "seat0".to_string(),
        capabilities: 3,
        focus: wm.focused_node.map_or(0, |n| (n.raw() + 100_000) as i64),
        devices: default_inputs(xkb_layouts, active_layout),
    }]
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
    let id = ws.raw() + 10_000;
    serialize_tree(wm)
        .nodes
        .into_iter()
        .flat_map(|out| out.nodes)
        .find(|n| n.id == id)
}
