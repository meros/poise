//! The nodes of one window, and writing nodes only where something changed.

use poise_math::{Rect, SpringConfig, Squircle};
use poise_scene::{Corner, Part, SceneGraph, SceneNodeId, SceneNodeKind};
use poise_types::WindowShadow;

#[derive(Debug, Clone, Copy)]
pub(super) struct WindowNodes {
    /// It has the window's geometry ([`SceneGraph::move_frame`]); the others are parts of it.
    pub(super) group_node: SceneNodeId,
    pub(super) blur_node: SceneNodeId,
    pub(super) shadow_node: SceneNodeId,
    pub(super) border_node: SceneNodeId,
    pub(super) surface_node: SceneNodeId,
    /// It left the space it was in and is not in the next one yet: it is above all of them.
    pub(super) loose: bool,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn update_node_if_changed(
    scene: &mut SceneGraph,
    id: SceneNodeId,
    visible: bool,
    z_index: i32,
    opacity: f32,
    clip: Option<Squircle>,
    kind: SceneNodeKind,
) {
    let unchanged = scene.get(id).is_some_and(|n| {
        n.visible == visible
            && n.z_index == z_index
            && (n.opacity - opacity).abs() <= 1e-5
            && n.clip == clip
            && n.kind == kind
    });
    if unchanged {
        return;
    }
    if let Some(n) = scene.get_mut(id) {
        n.visible = visible;
        n.z_index = z_index;
        n.opacity = opacity;
        n.clip = clip;
        n.kind = kind;
    }
}

/// Write a node of the window in `group`, that follows it as `part` says. `clip` is for one with
/// corners of its own.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_part(
    scene: &mut SceneGraph,
    (group, id): (SceneNodeId, SceneNodeId),
    part: Part,
    visible: bool,
    z_index: i32,
    opacity: f32,
    clip: Option<Squircle>,
    mut kind: SceneNodeKind,
) {
    let Some(shape) = scene.set_part(group, id, part) else {
        return;
    };
    if let (Some(line), SceneNodeKind::HaloOutline { thickness, .. }) = (shape.line, &mut kind) {
        *thickness = line;
    }
    let clip = if part.corner == Corner::Own {
        clip
    } else {
        shape.clip
    };
    update_node_if_changed(scene, id, visible, z_index, opacity, clip, kind);
    scene.place_rect(id, shape.rect);
    if scene
        .get(id)
        .is_some_and(|n| n.transform != shape.transform)
        && let Some(n) = scene.get_mut(id)
    {
        n.transform = shape.transform;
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
        scene.animate_rect_to(id, rect, spring);
    } else {
        scene.place_rect(id, rect);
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

/// How the room of a shadow lies around what casts it: as far as it reaches, moved by its offset.
pub(crate) fn shadow_part(shadow: &WindowShadow) -> Part {
    let ([x, y], reach) = (shadow.offset, shadow.blur_radius);
    Part {
        by: [x - reach, y - reach, x + reach, y + reach],
        ..Part::new(poise_scene::Hold::Outer, Corner::Outer(0.0))
    }
}
