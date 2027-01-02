//! The spaces of the desktop: which are seen, which are drawn moved or scaled in a group of their
//! own, and how high each item of them lies.

use poise_desktop::{Desktop, FrameKind, Item, Motion, Shown, Space, SpaceId, View};
use poise_math::Rect;
use poise_scene::{NodeView, SceneGraph, SceneNodeId, SceneNodeKind, Transition};
use poise_shell::{Edges, World};
use poise_types::{OutputId, WindowId};

use super::nodes::ungroup;
use super::sight;
use super::{SceneReconciler, WindowVisualState};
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

/// Those with something fullscreen, above the panels and all other spaces, below what is
/// fullscreen in its place.
const Z_SPACES_FULL: (i32, i32) = (485, 494);

/// What goes to another output while one of those is seen: above everything, as always.
const Z_TRAVELS_OVER_FULL: i32 = 495;

/// What the pointer carries, above them.
const Z_CARRIED: i32 = 496;

/// What the look drew of one space last time.
#[derive(Debug, Clone, Copy)]
pub(super) struct SpaceSeen {
    /// On screen, or about to be.
    pub(super) visible: bool,
    pub(super) output: Option<OutputId>,
    /// How far its strip was scrolled, when it showed whole and in its place: not in an overview,
    /// a switcher or beside another one in a swipe.
    pub(super) plain: Option<poise_math::Point>,
    /// How far it was last told to scroll, and how much farther it goes once its strip need not
    /// wait for clients any more.
    pub(super) stands: poise_math::Point,
    pub(super) still_to_go: poise_math::Point,
    /// Where it was told to go.
    pub(super) to: View,
}

/// Whether anything shows of a space that is not meant to: it still fades out in its `group`.
fn is_drawn(group: Option<&SceneNodeId>, scene: &SceneGraph) -> bool {
    let view = group.and_then(|&g| scene.node_view(g));
    view.is_some_and(|v| v.opacity > 0.001)
}

impl SceneReconciler {
    /// The group node that the windows of `space` are in while it shows moved.
    #[must_use]
    pub fn space_group(&self, space: SpaceId) -> Option<SceneNodeId> {
        self.space_groups.get(&space).copied()
    }

    /// How much farther `space` will be scrolled than it is now, as its strip waits for clients.
    /// What does not wait, as a window on its way to fullscreen, is drawn that much beside its
    /// place in the strip: so it is where it belongs on screen, and stays there when the strip and
    /// it go the same way in opposite directions.
    pub(crate) fn still_to_go(&self, space: Option<SpaceId>) -> poise_math::Point {
        let seen = space.and_then(|s| self.spaces_seen.get(&s));
        seen.map_or(poise_math::Point::ZERO, |s| s.still_to_go)
    }

    /// The spaces that showed whole and in their place in the last pass and do not show on that
    /// output any more, with the output.
    pub(crate) fn gone_from_view<'a>(
        &'a self,
        desktop: &'a Desktop,
    ) -> impl Iterator<Item = (SpaceId, OutputId)> + 'a {
        self.spaces_seen.iter().filter_map(|(&id, seen)| {
            let output = seen.output.filter(|_| seen.visible)?;
            let at = seen.plain?;
            let gone = desktop.space(id).is_none_or(|s| {
                // One that a swipe had moved aside is out of sight already.
                s.output != Some(output) || (!s.view.is_visible() && s.view.offset == at)
            });
            gone.then_some((id, output))
        })
    }

    /// What has faded out since the last frame was not seen any more when the news came, and what
    /// has come to rest was there, however long ago that frame was. What something fullscreen
    /// covers is in its place, also when the news is that it waits.
    pub(super) fn catch_up(&mut self, scene: &mut SceneGraph, now_ms: u64) {
        for (&window, seen) in &mut self.window_visuals {
            if !seen.last_visible {
                continue;
            }
            let space = seen.space.filter(|s| {
                let seen = self.spaces_seen.get(s);
                seen.is_some_and(|s| !s.visible)
            });
            if space.is_some_and(|s| !is_drawn(self.space_groups.get(&s), scene)) {
                seen.last_visible = false;
            }
            if self.covers.has_faded(window, now_ms) {
                (seen.last_visible, seen.under_cover) = (false, true);
                if let Some(nodes) = self.window_nodes.get(&window).filter(|n| !n.loose) {
                    let corner = self.config.corner_exponent;
                    scene.move_frame(nodes.group_node, seen.goal, None, corner, Transition::Jump);
                }
            }
        }
        let nodes = &self.window_nodes;
        let arrived = |w| {
            let node = nodes.get(&w);
            node.is_none_or(|n| !scene.frame_moves(n.group_node))
        };
        self.covers.end_crossings(arrived);
    }

    /// Whether `space` has stopped moving, wherever it is drawn.
    #[must_use]
    pub fn space_settled(&self, space: SpaceId, scene: &SceneGraph) -> bool {
        self.space_groups
            .get(&space)
            .is_none_or(|&group| scene.node_view_settled(group))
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
        space.view.is_visible() || is_drawn(self.space_groups.get(&id), scene)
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
                        && (self.settle.is_held(other) || scene.frame_moves(nodes.group_node))
                        && (scene.frame(nodes.group_node))
                            .and_then(|f| f.rect().intersection(rect))
                            .is_some_and(|i| i.w > 1.0 && i.h > 1.0)
                })
        })
    }

    /// Before the spaces change: take each window that goes to another space, or to another output
    /// with its picture, out of the one it is drawn in. It goes on from where it is on screen,
    /// above everything, until it is in the next one ([`Self::reconcile_window`]). One that becomes
    /// fullscreen, or stops being it, too: its space may show otherwise at once.
    pub(super) fn loosen_windows(&mut self, desktop: &Desktop, scene: &mut SceneGraph) {
        for p in desktop.placements() {
            let Some(seen) = self.window_visuals.get(&p.window) else {
                continue;
            };
            let space = p.space.and_then(|s| desktop.space(s));
            let picture = space.is_some_and(|s| s.picture.is_some());
            let full = p.frame.kind == FrameKind::Fullscreen;
            let moved = seen.space != p.space
                || full != seen.told_full
                || picture && space.is_some_and(|s| self.journeys.crossed(s.id));
            if moved
                && seen.last_visible
                && let Some(nodes) = self.window_nodes.get_mut(&p.window)
            {
                // Also one that flies already: the picture it flies to is elsewhere at once.
                nodes.loose = true;
                scene.reparent_frame(nodes.group_node, scene.root);
            }
        }
    }

    /// Whether `window` is about to fly to another picture, once the clients there are ready.
    pub(crate) fn waits_to_fly(&self, window: WindowId) -> bool {
        self.settle.is_held(window) && (self.window_nodes.get(&window)).is_some_and(|n| n.loose)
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

    /// Give a group node to each space that shows moved, scaled or faded, and move it with
    /// `move_view`. A space that is back at rest gives its windows back to the root.
    pub(super) fn update_spaces(
        &mut self,
        desktop: &Desktop,
        world: &World,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        self.entered.clear();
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
        self.spaces_seen
            .retain(|id, _| desktop.space(*id).is_some());

        for space in &desktop.spaces {
            let part = self.passages.part(space.id);
            let waits = self.passages.waits(space.id);
            let below_other = matches!(part, Some(Part::Sinks | Part::Rises));
            let target = match part {
                Some(Part::Sinks) => passage::below(space),
                Some(Part::Rises | Part::Travels) => passage::whole(space),
                None => {
                    (self.fades_where_it_is(desktop, world, space, scene)).unwrap_or(space.view)
                }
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
                || space.picture.is_some();
            // A picture without items has a group too: where a drop would land is drawn in it, also
            // above a strip on which nothing floats, and fades out there.
            let in_use = space.picture.is_some()
                || desktop.items.iter().any(|i| i.space() == Some(space.id));
            let seen = self.spaces_seen.get(&space.id).copied();
            let to = sight::node_view(target);
            let transition = if self.journeys.crossed(space.id) {
                Transition::Jump
            } else {
                let runs = (self.space_groups.get(&space.id)).and_then(|&g| scene.view_spring(g));
                if target.motion == Motion::SettleFast {
                    self.fast_unless(runs)
                } else {
                    self.spring_for(target.motion)
                }
            };
            let before = self.space_groups.get(&space.id).copied();
            let group = match before {
                Some(group) => Some(group),
                None if in_use && moved => {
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
                    self.space_groups.insert(space.id, group);
                    Some(group)
                }
                None => None,
            };
            let mut stands = space.view.offset;
            if let Some(group) = group {
                let new = before.is_none();
                let on = (desktop, world);
                let transition =
                    self.enter(on, (space, target), (group, new), transition, scene, now_ms);
                // A strip is scrolled together with its windows, so it waits when they do, also
                // while its workspace comes into sight or goes to another output. What fingers let
                // go of does not: it goes back from where they had it.
                // Only the scroll waits: a workspace that comes into sight is seen, and whole.
                let stays = waits
                    || self.settle.holds(Some(space.id))
                        && !scene.view_held(group)
                        && matches!(target.motion, Motion::Settle | Motion::SettleFast)
                        && passage::shows_plainly(space)
                        && seen.is_some_and(|s| s.plain.is_some());
                if stays {
                    stands = seen.map_or(stands, |s| s.stands);
                }
                if !waits {
                    let offset = if stays { stands } else { to.offset };
                    let to = NodeView { offset, ..to };
                    scene.move_view(group, to, space.pivot, transition, now_ms);
                }
                // Nobody means what goes away.
                let hits = (!target.is_visible()).then_some(Rect::ZERO);
                scene.set_hit_place(group, hits);
                let back = !moved && !stays && scene.node_view_settled(group);
                if !in_use || back {
                    self.drop_space_group(space.id, scene);
                } else if part == Some(Part::Travels) {
                    if !waits {
                        self.move_cut(space, clipped, group, scene);
                    }
                } else if moved {
                    if let Some(clip) = self.space_clips.get(&space.id).copied() {
                        scene.place_rect(clip, clip_to);
                        if scene
                            .get(clip)
                            .is_some_and(|n| n.clip_rect != Some(clip_to))
                            && let Some(n) = scene.get_mut(clip)
                        {
                            n.clip_rect = Some(clip_to);
                        }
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
                    let part = space.picture;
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
                    plain: passage::shows_plainly(space).then_some(space.view.offset),
                    stands,
                    still_to_go: poise_math::Point::new(
                        space.view.offset.x - stands.x,
                        space.view.offset.y - stands.y,
                    ),
                    to: target,
                },
            );
        }

        self.step_over_panels(desktop, world, scene);

        // Spaces that show moved are below what is at the root, in the order of their items. One
        // with something fullscreen is above the panels, as that is when it does not move.
        let mut z = Z_SPACES.0;
        let mut z_full = Z_SPACES_FULL.0;
        let carried: Vec<SpaceId> = (desktop.placements())
            .filter(|p| p.carried.is_some())
            .filter_map(|p| p.space)
            .collect();
        let mut placed: Vec<SpaceId> = Vec::new();
        // What goes to another output is above all of them.
        let spaces = |travels: bool| {
            let passages = &self.passages;
            (desktop.items.iter().filter_map(Item::space))
                .filter(move |s| passages.travels(Some(*s)) == travels)
        };
        // Pictures without items hold no more than previews, which are above every picture.
        let pictures = desktop.spaces.iter().filter(|s| s.picture.is_some());
        let empty = (pictures.map(|s| s.id))
            .filter(|id| !desktop.items.iter().any(|i| i.space() == Some(*id)));
        for space in spaces(false).chain(empty).chain(spaces(true)) {
            let Some(&group) = self.space_groups.get(&space) else {
                continue;
            };
            if placed.contains(&space) {
                continue;
            }
            placed.push(space);
            let is_full = self.covers.over.contains(space);
            let height = if carried.contains(&space) {
                Z_CARRIED
            } else if self.passages.travels(Some(space)) && z_full > Z_SPACES_FULL.0 {
                Z_TRAVELS_OVER_FULL
            } else if is_full {
                z_full
            } else {
                z
            };
            // The clip parent stacks among the root's children; the group keeps the same
            // height so that it reads as the space's.
            for node in [Some(group), self.space_clips.get(&space).copied()]
                .into_iter()
                .flatten()
            {
                if let Some(n) = scene.get_mut(node)
                    && n.z_index != height
                {
                    n.z_index = height;
                }
            }
            if is_full {
                z_full = (z_full + 1).min(Z_SPACES_FULL.1);
            } else {
                z = (z + 1).min(Z_SPACES.1);
            }
        }
    }

    /// Which spaces lie above the panels, as they are drawn now.
    fn step_over_panels(&mut self, desktop: &Desktop, world: &World, scene: &SceneGraph) {
        let mut over = std::mem::take(&mut self.covers.over);
        over.step(desktop, world, |space| {
            let view = match self.space_groups.get(&space.id) {
                Some(&group) => scene.node_view(group).unwrap_or(NodeView::REST),
                None if space.view.is_visible() => return Some((space.camera(), Some(space.clip))),
                None => return None,
            };
            // One that comes starts at nothing.
            if !space.view.is_visible() && !sight::is_seen(view) {
                return None;
            }
            // What is fullscreen does not wait with its strip.
            let on = self.still_to_go(Some(space.id));
            let camera = View {
                offset: view.offset.offset(on.x, on.y),
                scale: view.scale,
                ..View::REST
            };
            let clip = self.space_clips.get(&space.id).and_then(|&c| scene.get(c));
            Some((camera.camera(space.pivot), clip.and_then(|n| n.clip_rect)))
        });
        self.covers.over = over;
    }

    /// Whether `space` is drawn whole and in its place, and nothing holds it.
    pub(crate) fn space_has_arrived(&self, space: &Space, scene: &SceneGraph) -> bool {
        passage::shows_plainly(space)
            && space.view.motion != Motion::Follow
            && self.passages.part(space.id).is_none()
            && self.space_groups.get(&space.id).is_none_or(|&group| {
                scene.node_view_settled(group)
                    && scene.node_view(group) == Some(sight::node_view(space.view))
            })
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
            // What goes to another output is also above what is fullscreen and leaves its place.
            let flies = self.passages.travels(item.space()) && !self.covers.over.is_empty();
            if self.covers.stays_above(item, high) || flies {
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
