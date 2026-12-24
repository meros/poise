//! IPC reports what the look draws, as sway does (step 6b, "IPC stays at today's values, on
//! purpose" in `docs/ENGINE_AND_SHELL.md`):
//!
//! - (a) an agent window with `border none` draws a 3 px border, and says so;
//! - (b) an agent window with the 2 px theme border draws 3 and says 3;
//! - (c) `window_rect` is where the client draws inside of the container, relative to `rect`;
//! - a window with `border none` and nothing drawn says `none` and keeps the thickness.
//!
//! The values are those of a real headless swayfx 0.6.1 (sway 1.12) with `default_border pixel 2`
//! and two tiles on 1280×720: `"border": "pixel"`, `"current_border_width": 2`, `rect` 640×720
//! and `window_rect` `{x: 2, y: 2, width: 636, height: 716}`; after `border none`, `"border":
//! "none"`, `"current_border_width": 2` and `window_rect` `{0, 0, 640, 720}`. Everything is
//! decoded with the types of `swayipc`.

use poise_ipc::{IpcMessage, IpcRouter, IpcSessionInfo, MessageType};
use poise_look_edge::ReconcilerConfig;
use poise_math::Rect;
use poise_shell_i3::ipc::{DrawnFrames, ShellIpc, drawn_frames};
use poise_testkit::LookRig;
use poise_wm::{AgentAnnotation, WindowId, WmEvent, WmState};
use swayipc_types::{Node, NodeBorder, NodeType, WindowChange, WindowEvent};

fn agent() -> AgentAnnotation {
    AgentAnnotation {
        status: Some("working".to_string()),
        ..AgentAnnotation::default()
    }
}

fn wm() -> WmState {
    let mut wm = WmState::new();
    wm.add_output("HEADLESS-1", Rect::new(0.0, 0.0, 1200.0, 600.0), 1.0);
    wm
}

/// Three tiles side by side with the 2 px theme border: a plain window, an agent with
/// `border none` and an agent with the theme border.
fn desktop() -> (WmState, LookRig, [WindowId; 3]) {
    let mut wm = wm();
    let plain = wm.open_window("plain", "plain").0;
    let bare = wm.open_window("bare", "bare").0;
    let _ = wm.run_commands("border none");
    let framed = wm.open_window("framed", "framed").0;
    let _ = wm.annotate_window(bare, agent());
    let _ = wm.annotate_window(framed, agent());
    let fx = LookRig::new(ReconcilerConfig::default());
    (wm, fx, [plain, bare, framed])
}

fn drawn(wm: &WmState, fx: &mut LookRig) -> DrawnFrames {
    let styles = fx.presence.styles(wm, &fx.look.overlays().spotlight);
    let metrics = fx.look.output_metrics(wm.outputs.keys().copied()).clone();
    let desktop = fx.cache.desktop(wm, &metrics, &styles);
    drawn_frames(&fx.look, desktop)
}

fn tree(wm: &mut WmState, drawn: Option<&DrawnFrames>) -> Node {
    let session = IpcSessionInfo {
        drawn,
        ..IpcSessionInfo::default()
    };
    let msg = IpcMessage::new(MessageType::GetTree, Vec::new());
    let out = IpcRouter::handle_message(&msg, wm, &session).expect("get_tree");
    serde_json::from_slice(&out.reply.payload).expect("a sway tree")
}

/// The window titled `name`.
fn window<'a>(node: &'a Node, name: &str) -> &'a Node {
    fn find<'a>(node: &'a Node, name: &str) -> Option<&'a Node> {
        let leaf = matches!(node.node_type, NodeType::Con | NodeType::FloatingCon)
            && node.nodes.is_empty();
        if leaf && node.name.as_deref() == Some(name) {
            return Some(node);
        }
        node.nodes
            .iter()
            .chain(&node.floating_nodes)
            .find_map(|n| find(n, name))
    }
    find(node, name).expect("window in the tree")
}

fn rect(r: swayipc_types::Rect) -> (i32, i32, i32, i32) {
    (r.x, r.y, r.width, r.height)
}

#[test]
fn trees_report_the_drawn_border_and_the_content_rect() {
    let (mut wm, mut fx, _) = desktop();
    let drawn = drawn(&wm, &mut fx);
    let tree = tree(&mut wm, Some(&drawn));

    // As sway with `default_border pixel 2`.
    let plain = window(&tree, "plain");
    assert_eq!(plain.border, NodeBorder::Pixel);
    assert_eq!(plain.current_border_width, 2);
    let (_, _, w, h) = rect(plain.rect);
    assert_eq!(rect(plain.window_rect), (2, 2, w - 4, h - 4));

    // (a) `border none`, but a status draws 3 px.
    let bare = window(&tree, "bare");
    assert_eq!(bare.border, NodeBorder::Pixel);
    assert_eq!(bare.current_border_width, 3);
    let (_, _, w, h) = rect(bare.rect);
    assert_eq!(rect(bare.window_rect), (3, 3, w - 6, h - 6));

    // (b) The theme's 2 px, widened to 3 by the status.
    let framed = window(&tree, "framed");
    assert_eq!(framed.border, NodeBorder::Pixel);
    assert_eq!(framed.current_border_width, 3);
    let (_, _, w, h) = rect(framed.rect);
    assert_eq!(rect(framed.window_rect), (3, 3, w - 6, h - 6));
}

#[test]
fn without_what_is_drawn_the_tree_says_what_the_wm_set() {
    let (mut wm, _, _) = desktop();
    let tree = tree(&mut wm, None);
    let bare = window(&tree, "bare");
    assert_eq!(
        (bare.border, bare.current_border_width),
        (NodeBorder::None, 2)
    );
    for name in ["plain", "framed"] {
        let node = window(&tree, name);
        assert_eq!(node.current_border_width, 2);
        let (_, _, w, h) = rect(node.rect);
        assert_eq!(rect(node.window_rect), (0, 0, w, h));
    }
}

#[test]
fn a_plain_border_none_says_none_and_keeps_the_thickness_as_sway() {
    let mut wm = wm();
    let _ = wm.open_window("bare", "bare");
    let _ = wm.run_commands("border none");
    let mut fx = LookRig::new(ReconcilerConfig::default());
    let now = drawn(&wm, &mut fx);
    let none = tree(&mut wm, Some(&now));
    let node = window(&none, "bare");
    assert_eq!(
        (node.border, node.current_border_width),
        (NodeBorder::None, 2)
    );
    assert_eq!(rect(node.window_rect), (0, 0, 1200, 600));

    // `border pixel` brings the same border back.
    let _ = wm.run_commands("border pixel");
    let now = drawn(&wm, &mut fx);
    let pixel = tree(&mut wm, Some(&now));
    let node = window(&pixel, "bare");
    assert_eq!(
        (node.border, node.current_border_width),
        (NodeBorder::Pixel, 2)
    );
    assert_eq!(rect(node.window_rect), (2, 2, 1196, 596));
}

#[test]
fn a_floating_border_none_keeps_the_floating_thickness() {
    let mut wm = wm();
    wm.floating_border_width = Some(5.0);
    let _ = wm.open_window("float", "float");
    let _ = wm.run_commands("floating enable");
    let _ = wm.run_commands("border none");
    let mut fx = LookRig::new(ReconcilerConfig::default());
    let drawn = drawn(&wm, &mut fx);
    let tree = tree(&mut wm, Some(&drawn));
    let node = window(&tree, "float");
    assert_eq!(
        (node.border, node.current_border_width),
        (NodeBorder::None, 5)
    );
}

#[test]
fn window_events_report_what_is_drawn_also_after_a_close() {
    let (mut wm, mut fx, [_, bare, _]) = desktop();
    let mut ipc = ShellIpc::default();
    let now = drawn(&wm, &mut fx);
    let focus = [WmEvent::FocusChanged { window: Some(bare) }];
    let now = ipc.remember_drawn(now, &focus);
    let encoded = IpcRouter::encode_wm_events(&focus, &wm, Some(&now));
    let event: WindowEvent = serde_json::from_slice(&encoded[0].1.payload).expect("event");
    assert_eq!(event.container.current_border_width, 3);

    let closed = wm.close_window(bare);
    let after = drawn(&wm, &mut fx);
    assert!(!after.contains_key(&bare.raw()), "gone from the desktop");
    let after = ipc.remember_drawn(after, &closed);
    let encoded = IpcRouter::encode_wm_events(&closed, &wm, Some(&after));
    let close = encoded
        .iter()
        .map(|(_, msg)| serde_json::from_slice::<WindowEvent>(&msg.payload).expect("event"))
        .find(|e| e.change == WindowChange::Close)
        .expect("a close event");
    assert_eq!(close.container.border, NodeBorder::Pixel);
    assert_eq!(close.container.current_border_width, 3);
}
