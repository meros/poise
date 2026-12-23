//! The floating shell's look: a flat background per output, and for each window a one-pixel
//! border, a title bar, a close box and the window itself. Title bar and close box carry the
//! shell's hit tags ([`crate::Part::tag`]), so the engine hands their clicks to the shell and
//! never to a client. It writes scene nodes only when the shell changed something.

use std::collections::BTreeMap;

use poise_math::{LinearRgba, Rect};
use poise_scene::{HitTag, SceneGraph, SceneNodeId, SceneNodeKind};
use poise_shell::Frame;
use poise_types::{OutputId, WindowId};

use crate::{Part, Placed};

/// The title bar's height, in logical pixels.
pub const TITLE_HEIGHT: f32 = 24.0;
/// The border's width, in logical pixels.
pub const BORDER: f32 = 1.0;
/// The close box's side.
const CLOSE: f32 = 16.0;

const BACKGROUND: LinearRgba = LinearRgba::new(0.05, 0.08, 0.12, 1.0);
const FRAME: LinearRgba = LinearRgba::new(0.02, 0.02, 0.02, 1.0);
const TITLE_ACTIVE: LinearRgba = LinearRgba::new(0.10, 0.30, 0.60, 1.0);
const TITLE_INACTIVE: LinearRgba = LinearRgba::new(0.30, 0.30, 0.30, 1.0);
const CLOSE_BOX: LinearRgba = LinearRgba::new(0.70, 0.15, 0.12, 1.0);

/// The background is below every window.
const Z_BACKGROUND: i32 = -100;
/// Each window takes four heights above the last: border, content, title, close box.
const Z_STEP: i32 = 4;

/// The nodes of one window.
#[derive(Debug, Clone, Copy)]
struct WindowNodes {
    border: SceneNodeId,
    title: SceneNodeId,
    close: SceneNodeId,
    /// `None` until the engine has a surface for the window.
    content: Option<SceneNodeId>,
}

/// What the look drew last.
#[derive(Debug, Default)]
pub struct FloatLook {
    backgrounds: BTreeMap<OutputId, SceneNodeId>,
    windows: BTreeMap<WindowId, WindowNodes>,
    anchors: BTreeMap<WindowId, SceneNodeId>,
    stale: bool,
    revision: u64,
}

impl FloatLook {
    /// Draw again at the next frame.
    pub fn invalidate(&mut self) {
        self.stale = true;
    }

    /// Where each window's popups attach: its content node.
    #[must_use]
    pub const fn anchors(&self) -> &BTreeMap<WindowId, SceneNodeId> {
        &self.anchors
    }

    /// Changes whenever the drawn windows change.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Bring the scene in line with `windows` (bottom to top). `false` when nothing changed.
    pub fn draw(
        &mut self,
        frame: &Frame<'_>,
        windows: &[Placed],
        focus: Option<WindowId>,
        scene: &mut SceneGraph,
    ) -> bool {
        // A window whose surface came since the last draw needs its content node.
        let missing_content = windows.iter().any(|p| {
            self.windows
                .get(&p.window)
                .is_none_or(|n| n.content.is_none())
                && frame.window_surface(p.window).is_some()
        });
        if !self.stale && !missing_content {
            return false;
        }
        self.stale = false;
        self.revision += 1;
        self.draw_backgrounds(frame, scene);

        let gone: Vec<WindowId> = self
            .windows
            .keys()
            .copied()
            .filter(|w| !windows.iter().any(|p| p.window == *w))
            .collect();
        for window in gone {
            if let Some(nodes) = self.windows.remove(&window) {
                for id in [
                    Some(nodes.border),
                    Some(nodes.title),
                    Some(nodes.close),
                    nodes.content,
                ]
                .into_iter()
                .flatten()
                {
                    scene.remove_node(id);
                }
            }
            self.anchors.remove(&window);
        }

        for (i, placed) in windows.iter().enumerate() {
            let z = i32::try_from(i).unwrap_or(i32::MAX / Z_STEP) * Z_STEP;
            let nodes = self.window_nodes(frame, scene, placed.window);
            let frame = placed.frame;
            let title = Rect::new(
                frame.x + BORDER,
                frame.y + BORDER,
                frame.w - 2.0 * BORDER,
                TITLE_HEIGHT,
            );
            let close = Rect::new(
                title.x + title.w - CLOSE - (TITLE_HEIGHT - CLOSE) / 2.0,
                title.y + (TITLE_HEIGHT - CLOSE) / 2.0,
                CLOSE,
                CLOSE,
            );
            let title_color = if focus == Some(placed.window) {
                TITLE_ACTIVE
            } else {
                TITLE_INACTIVE
            };
            set_node(scene, nodes.border, frame, z, Some(FRAME), HitTag::Auto);
            set_node(
                scene,
                nodes.title,
                title,
                z + 2,
                Some(title_color),
                HitTag::Shell(Part::Title.tag(placed.window)),
            );
            set_node(
                scene,
                nodes.close,
                close,
                z + 3,
                Some(CLOSE_BOX),
                HitTag::Shell(Part::Close.tag(placed.window)),
            );
            if let Some(content) = nodes.content {
                set_node(scene, content, placed.content(), z + 1, None, HitTag::Auto);
                self.anchors.insert(placed.window, content);
            }
        }
        true
    }

    fn draw_backgrounds(&mut self, frame: &Frame<'_>, scene: &mut SceneGraph) {
        let world = frame.world;
        let gone: Vec<OutputId> = self
            .backgrounds
            .keys()
            .copied()
            .filter(|o| world.output(*o).is_none())
            .collect();
        for output in gone {
            if let Some(id) = self.backgrounds.remove(&output) {
                scene.remove_node(id);
            }
        }
        for (output, info) in world.outputs() {
            let id = *self.backgrounds.entry(output).or_insert_with(|| {
                scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect { color: BACKGROUND },
                    info.rect,
                )
            });
            set_node(scene, id, info.rect, Z_BACKGROUND, None, HitTag::Auto);
        }
    }

    fn window_nodes(
        &mut self,
        frame: &Frame<'_>,
        scene: &mut SceneGraph,
        window: WindowId,
    ) -> WindowNodes {
        let solid = |scene: &mut SceneGraph, color| {
            scene.add_node(scene.root, SceneNodeKind::SolidRect { color }, Rect::ZERO)
        };
        let nodes = *self.windows.entry(window).or_insert_with(|| WindowNodes {
            border: solid(scene, FRAME),
            title: solid(scene, TITLE_INACTIVE),
            close: solid(scene, CLOSE_BOX),
            content: None,
        });
        if nodes.content.is_some() {
            return nodes;
        }
        let Some(surface) = frame.window_surface(window) else {
            return nodes;
        };
        let content = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface,
                window: Some(window),
                use_frozen_snapshot: false,
            },
            Rect::ZERO,
        );
        let nodes = WindowNodes {
            content: Some(content),
            ..nodes
        };
        self.windows.insert(window, nodes);
        nodes
    }
}

/// Write a node's place, height, colour and hit tag, touching the scene only where they differ.
fn set_node(
    scene: &mut SceneGraph,
    id: SceneNodeId,
    rect: Rect,
    z: i32,
    color: Option<LinearRgba>,
    hit: HitTag,
) {
    let Some(node) = scene.get(id) else { return };
    let color_same = match (&node.kind, color) {
        (SceneNodeKind::SolidRect { color: old }, Some(new)) => *old == new,
        _ => true,
    };
    if node.local_rect == rect && node.z_index == z && node.hit == hit && color_same {
        return;
    }
    if let Some(node) = scene.get_mut(id) {
        node.local_rect = rect;
        node.z_index = z;
        node.hit = hit;
        if let (SceneNodeKind::SolidRect { color: old }, Some(new)) = (&mut node.kind, color) {
            *old = new;
        }
    }
}
