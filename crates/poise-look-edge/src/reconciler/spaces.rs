//! The spaces of the desktop: which are seen, which are drawn moved or scaled in a group of their
//! own, and how high each item of them lies.

use poise_desktop::{Desktop, Item, Placement, Shown, Space, SpaceId, View};
use poise_math::Rect;
use poise_scene::{NodeView, SceneGraph, SceneNodeId, SceneNodeKind, Transition};
use poise_shell::{Edges, World};
use poise_types::{OutputId, WindowId};

use super::nodes::ungroup;
use super::{SceneReconciler, WindowVisualState};
use crate::edge;
use crate::journey::Flight;
use crate::passage::{self, Part};

/// How much higher the tiles of a workspace are that goes to another output: above the windows of
/// every output it passes.
const Z_TRAVELS: i32 = 120;

/// Bands of heights at the root, low to high. Each item takes [`Z_STEP`] of them, so that the
/// track, slots, indicators and labels of a title bar stay between it and the next item.
const Z_TILES: (i32, i32) = (10, 249);

/// Fullscreen and what is above it, below the `top` layer (600).
pub(super) const Z_FULLSCREEN: (i32, i32) = (500, 599);

const Z_STEP: i32 = 4;

/// Spaces that show moved are drawn in a group of their own, from here, above the `bottom` layer.
const Z_SPACES: (i32, i32) = (-80, -11);

/// What the look drew of one space last time.
#[derive(Debug, Clone, Copy)]
pub(super) struct SpaceSeen {
    /// On screen, or about to be.
    pub(super) visible: bool,
    pub(super) output: Option<OutputId>,
}

impl SceneReconciler {
    /// The group node that the windows of `space` are in while it shows moved.
    #[must_use]
    pub fn space_group(&self, space: SpaceId) -> Option<SceneNodeId> {
        self.space_groups.get(&space).copied()
    }

    /// Whether `space` has stopped moving, wherever it is drawn.
    #[must_use]
    pub fn space_settled(&self, space: SpaceId, scene: &SceneGraph) -> bool {
        self.space_groups
            .get(&space)
            .is_none_or(|&group| scene.node_view_settled(group))
    }

    /// How far to the right of where it goes `space` is drawn, while it is drawn moved.
    #[must_use]
    pub fn space_behind(&self, space: SpaceId, scene: &SceneGraph) -> Option<f32> {
        let group = self.space_groups.get(&space)?;
        scene.view_behind(*group).map(|behind| behind.x)
    }

    /// Whether `space` is drawn where it is, neither moved nor on the way back. A space that is
    /// only clipped (a strip whose viewport is at its start) is at rest.
    #[must_use]
    pub fn space_at_rest(&self, space: SpaceId, scene: &SceneGraph) -> bool {
        self.space_groups.get(&space).is_none_or(|&group| {
            scene.node_view_settled(group)
                && scene
                    .node_view(group)
                    .is_none_or(|v| v == poise_scene::NodeView::REST)
        })
    }

    /// Whether what is on `space` is on screen now: always for no space, else while the space is
    /// meant to be, or still fades out.
    pub(crate) fn space_visible(
        &self,
        desktop: &Desktop,
        space: Option<SpaceId>,
        scene: &SceneGraph,
    ) -> bool {
        let Some(id) = space else {
            return true;
        };
        let Some(space) = desktop.space(id) else {
            return false;
        };
        let fading = self
            .space_groups
            .get(&id)
            .and_then(|&g| scene.node_view(g))
            .is_some_and(|v| v.opacity > 0.001);
        space.view.is_visible() || fading
    }

    /// Whether a shown tiled window other than `window`, under `parent`, is still drawn over
    /// `rect`, the frame `window` will take, and is on its way out of it: held at its old rect
    /// or moving. One at rest stays where it is, so waiting for it would gain nothing.
    pub(super) fn covers_shown_tiled(
        &self,
        window: WindowId,
        parent: SceneNodeId,
        rect: Rect,
        scene: &SceneGraph,
    ) -> bool {
        self.window_nodes.iter().any(|(&other, nodes)| {
            other != window
                && !self.settle.is_opening(other)
                && self
                    .window_visuals
                    .get(&other)
                    .is_some_and(|v| v.last_visible && !v.last_floating)
                && scene.get(nodes.group_node).is_some_and(|g| {
                    g.visible
                        && g.parent == Some(parent)
                        && (self.settle.is_held(other)
                            || g.anim_rect.as_ref().is_some_and(|s| !s.is_settled()))
                        && g.local_rect
                            .intersection(rect)
                            .is_some_and(|i| i.w > 1.0 && i.h > 1.0)
                })
        })
    }

    /// The way of window `p`, that the pointer has let go or that was in another picture, to its
    /// place in `picture`, whose group is `group`. `None` when it is there, or does not fly.
    pub(super) fn flight(
        &self,
        p: &Placement,
        picture: Option<&Space>,
        group: SceneNodeId,
        scene: &SceneGraph,
    ) -> Option<Flight> {
        let nodes = self.window_nodes.get(&p.window)?;
        if !nodes.carried || p.carried.is_some() || p.view.is_some_and(|v| v.scale != 1.0) {
            return None;
        }
        let (space, node) = (picture?, nodes.view_node?);
        let above = scene.get(node)?.parent.filter(|above| *above != group)?;
        let flight = Flight::new(above, space);
        (!flight.is_over(node, scene)?).then_some(flight)
    }

    /// Take window `p` out of the picture it is drawn in, to fly to another one from there
    /// ([`Self::flight`]). One that is not drawn, or that the pointer has, is left alone.
    pub(crate) fn lift_window(&mut self, p: &Placement, scene: &mut SceneGraph, now_ms: u64) {
        if !self.was_drawn(p.window)
            || p.shown != Shown::Normal
            || p.carried.is_some()
            || p.view.is_some_and(|v| v.scale != 1.0)
        {
            return;
        }
        let Some(nodes) = self.window_nodes.get_mut(&p.window) else {
            return;
        };
        let Some(group) = scene.get(nodes.group_node) else {
            return;
        };
        let (rect, parent, z) = (group.local_rect, group.parent, group.z_index);
        let view = nodes.view_node.unwrap_or_else(|| {
            let view = scene.add_node(parent.unwrap_or(scene.root), edge::GROUP, rect);
            if let Some(n) = scene.get_mut(view) {
                n.z_index = z;
            }
            let (rest, at) = (NodeView::REST, rect.center());
            scene.move_view(view, rest, at, Transition::Jump, now_ms);
            scene.reparent(nodes.group_node, view);
            view
        });
        scene.reparent_view(view, scene.root);
        nodes.view_node = Some(view);
        nodes.carried = true;
    }

    /// Whether `window` is about to fly to another picture, once the clients there are ready.
    pub(crate) fn waits_to_fly(&self, window: WindowId) -> bool {
        self.settle.is_held(window) && (self.window_nodes.get(&window)).is_some_and(|n| n.carried)
    }

    /// The height of the item at `index` of the desktop.
    pub(crate) fn height_of(&self, index: usize) -> i32 {
        self.heights[index]
    }

    /// Give the windows of `id` back to the root and drop its group and clip.
    fn drop_space_group(&mut self, id: SpaceId, scene: &mut SceneGraph) {
        if let Some(group) = self.space_groups.remove(&id) {
            ungroup(scene, group);
        }
        if let Some(clip) = self.space_clips.remove(&id) {
            ungroup(scene, clip);
        }
    }

    /// The spaces that slide and were on screen in the last pass.
    fn sheets(&self, desktop: &Desktop) -> Vec<Space> {
        let was_shown = |s: &&Space| self.last_shown_on(s.id) == s.output;
        let sliding = desktop.spaces.iter().filter(|s| s.slide.is_some());
        sliding.filter(was_shown).cloned().collect()
    }

    /// Let `space`, new in `group`, come in as a part of the sheet that slides on its output:
    /// beside the spaces of `sheets` where they are now, and as fast as they are.
    fn join_sheet(
        &self,
        sheets: &[Space],
        space: &Space,
        group: SceneNodeId,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let on_output = || sheets.iter().filter(|s| s.output == space.output);
        // They are as far apart now as where they go.
        let apart = |s: &Space| {
            let (to, other) = (space.view.offset, s.view.offset);
            poise_math::Point::new(to.x - other.x, to.y - other.y)
        };
        let moving = on_output().find_map(|s| Some((s, *self.space_groups.get(&s.id)?)));
        if let Some((s, other)) = moving {
            scene.join_view(group, other, apart(s), space.pivot);
        } else if let Some(s) = on_output().next() {
            let from = NodeView {
                offset: apart(s),
                ..NodeView::REST
            };
            scene.move_view(group, from, space.pivot, Transition::Jump, now_ms);
        }
    }

    /// Give a group node to each space that shows moved, scaled or faded, and move it with
    /// `move_view`. A space that is back at rest gives its windows back to the root.
    pub(super) fn update_spaces(
        &mut self,
        desktop: &Desktop,
        world: &World,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let all_outputs = world.outputs().map(|(_, o)| o.rect).reduce(Rect::union);
        // Spaces that are gone.
        let gone: Vec<SpaceId> = self
            .space_groups
            .keys()
            .copied()
            .filter(|id| desktop.space(*id).is_none())
            .collect();
        for id in gone {
            self.drop_space_group(id, scene);
        }
        let sheets = self.sheets(desktop);
        self.spaces_seen
            .retain(|id, _| desktop.space(*id).is_some());

        for space in &desktop.spaces {
            let part = self.passages.part(space.id);
            let waits = self.passages.waits(space.id);
            let below_other = matches!(part, Some(Part::Sinks | Part::Rises));
            let target = match part {
                Some(Part::Sinks) => passage::below(space),
                Some(Part::Rises | Part::Travels) => passage::whole(space),
                None => space.view,
            };
            // What sinks or rises stays on its own output.
            let clip_to = (space.output.filter(|_| below_other))
                .and_then(|o| world.output(o))
                .map_or(space.clip, |o| o.rect);
            let at_place = target.offset == poise_math::Point::ZERO && target.scale == 1.0;
            // Kept to part of the desktop at rest, as a strip whose viewport is at its start.
            let clipped = target.is_visible() && all_outputs.is_some_and(|all| space.clip != all);
            let moved = target.is_visible() && !(at_place && target.opacity == 1.0)
                || below_other
                || clipped
                || space.picture.is_some()
                || space.slide.is_some();
            let has_items = desktop.items.iter().any(|i| i.space() == Some(space.id));
            let seen = self.spaces_seen.get(&space.id).copied();
            let to = NodeView {
                offset: target.offset,
                scale: target.scale,
                opacity: target.opacity,
            };
            let transition = if self.journeys.crossed(space.id) {
                Transition::Jump
            } else {
                self.spring_for(target.motion)
            };
            let group = match self.space_groups.get(&space.id).copied() {
                Some(group) => Some(group),
                None if has_items && moved => {
                    let clip = scene.add_node(
                        scene.root,
                        SceneNodeKind::Group {
                            offscreen_required: false,
                        },
                        clip_to,
                    );
                    if let Some(n) = scene.get_mut(clip) {
                        n.clip_rect = Some(clip_to);
                    }
                    self.space_clips.insert(space.id, clip);
                    let group = scene.add_node(
                        clip,
                        SceneNodeKind::Group {
                            offscreen_required: false,
                        },
                        clip_to,
                    );
                    // From where it was last drawn: at rest, or out of sight at the place it
                    // comes in from.
                    let start = if part == Some(Part::Sinks) {
                        passage::whole(space)
                    } else if part == Some(Part::Rises) {
                        passage::below(space)
                    } else if seen.is_some_and(|s| s.visible) {
                        View::REST
                    } else {
                        space.enter_from.unwrap_or(View {
                            opacity: 0.0,
                            ..target
                        })
                    };
                    let from = NodeView {
                        offset: start.offset,
                        scale: start.scale,
                        opacity: start.opacity,
                    };
                    scene.move_view(group, from, space.pivot, Transition::Jump, now_ms);
                    if space.slide.is_some() && !seen.is_some_and(|s| s.visible) {
                        self.join_sheet(&sheets, space, group, scene, now_ms);
                    }
                    self.space_groups.insert(space.id, group);
                    Some(group)
                }
                None => None,
            };
            if let Some(group) = group {
                if !waits {
                    // Scaled around another output's middle it would jump.
                    let pivot = (part == Some(Part::Travels))
                        .then(|| scene.view_pivot(group))
                        .flatten()
                        .unwrap_or(space.pivot);
                    scene.move_view(group, to, pivot, transition, now_ms);
                }
                // Nobody means what goes away.
                let hits = (part == Some(Part::Sinks)).then_some(Rect::ZERO);
                scene.set_hit_place(group, hits);
                scene.set_hits_ahead(group, space.slide.and_then(|s| s.hits));
                let back = !moved && scene.node_view_settled(group);
                if !has_items || back {
                    self.drop_space_group(space.id, scene);
                } else if part == Some(Part::Travels) {
                    if !waits {
                        self.move_cut(space, clipped, group, scene);
                    }
                } else if moved {
                    if let Some(clip) = self.space_clips.get(&space.id).copied()
                        && let Some(n) = scene.get_mut(clip)
                        && (n.clip_rect != Some(clip_to)
                            || n.local_rect != clip_to
                            || n.anim_rect.is_some())
                    {
                        n.clip_rect = Some(clip_to);
                        n.local_rect = clip_to;
                        n.anim_rect = None;
                    }
                    // Drawn only where its output is, until it is back at rest: on the way
                    // back the desktop already says all outputs.
                    let only_output = Some(clip_to);
                    if let Some(n) = scene.get_mut(group)
                        && (n.only_output != only_output || n.local_rect != clip_to)
                    {
                        n.only_output = only_output;
                        n.local_rect = clip_to;
                    }
                    // Unlike the clip above it, this one moves with the picture.
                    let part = space.picture.or(space.slide.map(|s| s.cut));
                    if let Some(n) = scene.get_mut(group)
                        && n.clip_rect != part
                    {
                        n.clip_rect = part;
                    }
                }
            }
            self.spaces_seen.insert(
                space.id,
                SpaceSeen {
                    visible: space.view.is_visible(),
                    output: space.output,
                },
            );
        }

        // Spaces that show moved are below what is at the root, in the order of their items.
        let mut z = Z_SPACES.0;
        let mut placed: Vec<SpaceId> = Vec::new();
        // What goes to another output is above all of them.
        let spaces = |travels: bool| {
            let passages = &self.passages;
            (desktop.items.iter().filter_map(Item::space))
                .filter(move |s| passages.travels(Some(*s)) == travels)
        };
        for space in spaces(false).chain(spaces(true)) {
            let Some(&group) = self.space_groups.get(&space) else {
                continue;
            };
            if placed.contains(&space) {
                continue;
            }
            placed.push(space);
            // The clip parent stacks among the root's children; the group keeps the same
            // height so that it reads as the space's.
            for node in [Some(group), self.space_clips.get(&space).copied()]
                .into_iter()
                .flatten()
            {
                if let Some(n) = scene.get_mut(node)
                    && n.z_index != z
                {
                    n.z_index = z;
                }
            }
            z = (z + 1).min(Z_SPACES.1);
        }
    }

    /// The height of each item, in the order of `desktop.items`: by its place in that order,
    /// within the band of tiles, or of what is fullscreen and above.
    /// The items are in the order they are drawn in, so no item takes a lower band than one
    /// before it: what comes after something fullscreen is above it too. Tiles next to each other
    /// in that order never overlap and share one height, as they always did, so that a hidden
    /// tab's ghost (two below) stays under all of them. What the user moved last
    /// ([`Placement::lifted`]) does overlap the tiles it passes, so it starts a run of its own,
    /// above them: the WM puts it after them. What is not drawn takes no rank, so that
    /// windows on other workspaces neither use up a band nor move what is on screen.
    ///
    /// What is not fullscreen any more keeps to that band until it is in its place, and lifts
    /// nothing that comes after it.
    pub(super) fn update_heights(&mut self, desktop: &Desktop) {
        self.heights.clear();
        let mut next = [Z_TILES.0, Z_FULLSCREEN.0];
        let tops = [Z_TILES.1, Z_FULLSCREEN.1];
        let mut floor = 0;
        // The height of the run of tiles that the last ranked item belongs to, and whether that
        // run is what the user moved last: those are above the others, never in their run.
        let mut tiles_at: Option<(i32, bool)> = None;
        let mut sinking = Z_TILES.0;
        for item in &desktop.items {
            if self.passages.sinks(item.space()) {
                // In a group of its own: they keep their order, and lift nothing outside of it.
                self.heights.push(sinking);
                sinking = (sinking + Z_STEP).min(Z_TILES.1 - (Z_STEP - 1));
                continue;
            }
            let fullscreen = match item {
                Item::Window(p) => p.in_fullscreen,
                Item::Group(g) => g.in_fullscreen,
            };
            let covered = item.shown() == Shown::Covered && self.item_shows(item) > 0.0;
            let band = usize::from(fullscreen).max(floor);
            let high = |w| {
                let seen: Option<&WindowVisualState> = self.window_visuals.get(&w);
                seen.is_some_and(|v| v.last_visible && v.last_base_z >= Z_FULLSCREEN.0)
            };
            if self.covers.stays_above(item, high) {
                let z = next[1];
                next[1] = (z + Z_STEP).min(tops[1] - (Z_STEP - 1));
                self.heights.push(z);
                continue;
            }
            if !desktop.is_visible(item) && !covered {
                self.heights.push(next[band]);
                continue;
            }
            if band != floor {
                tiles_at = None;
            }
            floor = band;
            let tile = matches!(item, Item::Window(p) if p.plan.states.tiled == Edges::ALL);
            let lifted = matches!(item, Item::Window(p) if p.lifted);
            let z = match tiles_at {
                Some((z, run_lifted)) if tile && run_lifted == lifted => z,
                _ => {
                    let z = next[band];
                    next[band] = (z + Z_STEP).min(tops[band] - (Z_STEP - 1));
                    z
                }
            };
            tiles_at = tile.then_some((z, lifted));
            let above = if band == 0 && self.passages.travels(item.space()) {
                Z_TRAVELS
            } else {
                0
            };
            self.heights
                .push((z + above).min(tops[band] - (Z_STEP - 1)));
        }
    }
}
