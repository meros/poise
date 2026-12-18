use poise_math::Rect;
use poise_wm::{Container, ContainerKind, NodeId, WmState};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeReply {
    pub success: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcOutput {
    pub id: u64,
    pub name: String,
    pub active: bool,
    pub focused: bool,
    pub scale: f32,
    pub current_workspace: Option<String>,
    pub rect: IpcRect,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcTreeNode {
    pub id: u64,
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub node_type: String,
    pub layout: String,
    pub focused: bool,
    pub rect: IpcRect,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
    pub fullscreen_mode: u8,
    pub marks: Vec<String>,
    pub nodes: Vec<IpcTreeNode>,
    pub floating_nodes: Vec<IpcTreeNode>,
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
            minor: 1,
            patch: 0,
            human_readable: "poise 0.1.0-alpha".to_string(),
            variant: "poise".to_string(),
        }
    }
}

#[must_use]
pub fn serialize_outputs(wm: &WmState) -> Vec<IpcOutput> {
    wm.outputs
        .values()
        .map(|o| IpcOutput {
            id: o.id.raw(),
            name: o.name.clone(),
            active: true,
            focused: wm.focused_output == Some(o.id),
            scale: o.scale,
            current_workspace: wm
                .workspaces
                .get(&o.active_workspace)
                .map(|w| w.name.clone()),
            rect: IpcRect::from(o.rect),
        })
        .collect()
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
    for out in wm.outputs.values() {
        let mut ws_nodes = Vec::new();
        for ws in wm.workspaces.values().filter(|w| w.output == Some(out.id)) {
            let root = wm.containers.get(&ws.root);
            let layout = root
                .and_then(Container::layout_mode)
                .map_or("splith", |m| m.sway_name())
                .to_string();
            let tiled_children = root
                .map(|r| {
                    r.children()
                        .iter()
                        .filter_map(|&cid| serialize_container(wm, cid))
                        .collect()
                })
                .unwrap_or_default();
            let floating_children = ws
                .floating
                .iter()
                .filter_map(|&fid| serialize_container(wm, fid))
                .collect();

            ws_nodes.push(IpcTreeNode {
                id: ws.id.raw() + 10_000,
                name: Some(ws.name.clone()),
                node_type: "workspace".to_string(),
                layout,
                focused: wm.active_workspace_id() == Some(ws.id) && wm.focused_node.is_none(),
                rect: IpcRect::from(wm.workspace_area(ws.id)),
                app_id: None,
                window_id: None,
                fullscreen_mode: 0,
                marks: Vec::new(),
                nodes: tiled_children,
                floating_nodes: floating_children,
            });
        }

        output_nodes.push(IpcTreeNode {
            id: out.id.raw() + 1_000,
            name: Some(out.name.clone()),
            node_type: "output".to_string(),
            layout: "output".to_string(),
            focused: false,
            rect: IpcRect::from(out.rect),
            app_id: None,
            window_id: None,
            fullscreen_mode: 0,
            marks: Vec::new(),
            nodes: ws_nodes,
            floating_nodes: Vec::new(),
        });
    }

    IpcTreeNode {
        id: 1,
        name: Some("root".to_string()),
        node_type: "root".to_string(),
        layout: "splith".to_string(),
        focused: false,
        rect: IpcRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        },
        app_id: None,
        window_id: None,
        fullscreen_mode: 0,
        marks: Vec::new(),
        nodes: output_nodes,
        floating_nodes: Vec::new(),
    }
}

fn serialize_container(wm: &WmState, id: NodeId) -> Option<IpcTreeNode> {
    let c = wm.containers.get(&id)?;
    let focused = wm.focused_node == Some(id);
    match &c.kind {
        ContainerKind::Branch {
            layout, children, ..
        } => Some(IpcTreeNode {
            id: id.raw() + 100_000,
            name: None,
            node_type: "con".to_string(),
            layout: layout.sway_name().to_string(),
            focused,
            rect: IpcRect::from(c.rect),
            app_id: None,
            window_id: None,
            fullscreen_mode: 0,
            marks: c.marks.clone(),
            nodes: children
                .iter()
                .filter_map(|&cid| serialize_container(wm, cid))
                .collect(),
            floating_nodes: Vec::new(),
        }),
        ContainerKind::Leaf(meta) => Some(IpcTreeNode {
            id: id.raw() + 100_000,
            name: Some(meta.title.clone()),
            node_type: if meta.floating {
                "floating_con".to_string()
            } else {
                "con".to_string()
            },
            layout: "none".to_string(),
            focused,
            rect: IpcRect::from(c.rect),
            app_id: Some(meta.app_id.clone()),
            window_id: Some(meta.window.raw()),
            fullscreen_mode: u8::from(meta.fullscreen),
            marks: c.marks.clone(),
            nodes: Vec::new(),
            floating_nodes: Vec::new(),
        }),
    }
}
