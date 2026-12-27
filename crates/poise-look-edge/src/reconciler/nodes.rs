//! The nodes of one window, and writing nodes only where something changed.

use poise_math::{Mat4, Rect, SpringConfig, Squircle};
use poise_scene::{SceneGraph, SceneNode, SceneNodeId, SceneNodeKind};
use poise_types::WindowShadow;

#[derive(Debug, Clone, Copy)]
pub(super) struct WindowNodes {
    pub(super) group_node: SceneNodeId,
    pub(super) blur_node: SceneNodeId,
    pub(super) shadow_node: SceneNodeId,
    pub(super) border_node: SceneNodeId,
    pub(super) surface_node: SceneNodeId,
    /// Between the space and the window group while `Placement.view` shows the window moved or
    /// scaled: `move_view` runs on it, so the open scale on the group composes with it.
    pub(super) view_node: Option<SceneNodeId>,
    /// The pointer carries the window, or let it go and it is not back at rest, or it flies from
    /// one picture to another: the view node goes on from where the copy was drawn.
    pub(super) carried: bool,
    /// Its layout shows it at another zoom than before, and the view is on its way there.
    pub(super) zooming: bool,
}

impl WindowNodes {
    pub(super) fn remove_all(self, scene: &mut SceneGraph) {
        // Removing the unified WindowGroup recursively removes all child visual & subsurface nodes.
        scene.remove_node(self.group_node);
        if let Some(view) = self.view_node {
            scene.remove_node(view);
        }
    }

    /// Put the window group back where its view node is, and drop the view node.
    pub(super) fn unwrap_view(&mut self, scene: &mut SceneGraph) {
        self.carried = false;
        if let Some(view) = self.view_node.take() {
            let parent = scene.get(view).and_then(|n| n.parent).unwrap_or(scene.root);
            scene.reparent(self.group_node, parent);
            scene.remove_node(view);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn update_node_if_changed(
    scene: &mut SceneGraph,
    id: SceneNodeId,
    visible: bool,
    z_index: i32,
    opacity: f32,
    only_output: Option<Rect>,
    clip: Option<Squircle>,
    transform: Mat4,
    kind: SceneNodeKind,
) {
    let unchanged = scene.get(id).is_some_and(|n| {
        n.visible == visible
            && n.z_index == z_index
            && (n.opacity - opacity).abs() <= 1e-5
            && n.only_output == only_output
            && n.clip == clip
            && n.transform.approx_eq(transform, 1e-5)
            && n.kind == kind
    });
    if unchanged {
        return;
    }
    if let Some(n) = scene.get_mut(id) {
        reach_at_once(n, &kind);
        n.visible = visible;
        n.z_index = z_index;
        n.opacity = opacity;
        n.only_output = only_output;
        n.clip = clip;
        n.transform = transform;
        n.kind = kind;
    }
}

pub(crate) fn set_node_rect(
    scene: &mut SceneGraph,
    id: SceneNodeId,
    rect: Rect,
    animate: bool,
    spring: SpringConfig,
) {
    if animate {
        let already_targeting = scene.get(id).is_some_and(|n| match &n.anim_rect {
            Some(s) => s.target().approx_eq(rect, 0.01) && s.x.config == spring,
            None => n.local_rect.approx_eq(rect, 0.01),
        });
        if !already_targeting {
            scene.animate_rect_to(id, rect, spring);
        }
    } else {
        let unchanged = scene
            .get(id)
            .is_some_and(|n| n.local_rect.approx_eq(rect, 1e-4) && n.anim_rect.is_none());
        if !unchanged && let Some(n) = scene.get_mut(id) {
            n.local_rect = rect;
            n.anim_rect = None;
        }
    }
}

pub(crate) fn remove_aux_node(scene: &mut SceneGraph, slot: &mut Option<SceneNodeId>) {
    if let Some(id) = slot.take() {
        scene.remove_node(id);
    }
}

/// Give what is in the group of a space back to the root, and remove the group.
pub(crate) fn ungroup(scene: &mut SceneGraph, group: SceneNodeId) {
    let children = scene
        .get(group)
        .map(|n| n.children.clone())
        .unwrap_or_default();
    for child in children {
        scene.reparent(child, scene.root);
    }
    scene.remove_node(group);
}

/// The room a shadow of `rect` takes: as far as it reaches, moved by its offset.
pub(crate) fn shadow_rect(rect: Rect, shadow: &WindowShadow) -> Rect {
    let reach = rect.expand(shadow.blur_radius);
    Rect::new(
        reach.x + shadow.offset[0],
        reach.y + shadow.offset[1],
        reach.w,
        reach.h,
    )
}

/// A shadow that reaches further or less far than it did has the room for that at once, also on
/// the way to another place. The fade of the lift moves the reach already: with a spring on it as
/// well, the shadow of a window that is put down swelled and bounced back.
fn reach_at_once(node: &mut SceneNode, to: &SceneNodeKind) {
    let room = |kind: &SceneNodeKind| match *kind {
        SceneNodeKind::WindowShadow {
            blur_radius: reach,
            offset: [x, y],
            ..
        } => Some([x - reach, y - reach, 2.0 * reach, 2.0 * reach]),
        _ => None,
    };
    let (Some(from), Some(to)) = (room(&node.kind), room(to)) else {
        return;
    };
    if from == to {
        return;
    }
    let [x, y, w, h] = std::array::from_fn(|i| to[i] - from[i]);
    let rect = &mut node.local_rect;
    *rect = Rect::new(rect.x + x, rect.y + y, rect.w + w, rect.h + h);
    if let Some(s) = &mut node.anim_rect {
        for (side, by) in [(&mut s.x, x), (&mut s.y, y), (&mut s.w, w), (&mut s.h, h)] {
            side.value += f64::from(by);
            side.target += f64::from(by);
        }
    }
}
