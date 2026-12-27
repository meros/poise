//! What goes from one picture of the overview to another flies there, above all pictures.
//!
//! In the overview a window can go to another workspace, and a workspace to another screen, while
//! both places are on screen (docs/STEP_BACK.md). A picture cuts what is in it and moves it along,
//! so a window that changed its picture at once would be seen to jump. Instead it leaves the old
//! picture where it is drawn, flies as one piece on the spring that the pictures move on, and is
//! in the new one once it is there. The titles of a group fly along with its windows.
//!
//! A workspace that goes to another screen is all of its windows and titles in flight; what is
//! left of its old picture is empty, so that is put in its new place at once.
//!
//! The desktop is state, so it does not say that something was moved. The look sees it: what was
//! drawn in one space, or on one output, is now in another.

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{Desktop, GroupId, Item, Motion, Space, SpaceId, View};
use poise_math::Point;
use poise_scene::{NodeView, SceneGraph, SceneNodeId};
use poise_types::{OutputId, WindowId};

use crate::cover::shift_tree;
use crate::edge::bar_of;
use crate::reconciler::{SceneReconciler, ungroup};

/// The way of something to its place in a picture, above all of them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Flight {
    /// What it hangs under until it is there.
    pub(crate) above: SceneNodeId,
    /// How the picture shows its space, scaled around this point.
    pub(crate) to: View,
    pub(crate) around: Point,
}

impl Flight {
    pub(crate) fn new(above: SceneNodeId, space: &Space) -> Self {
        Self {
            above,
            to: space.view,
            around: space.pivot,
        }
    }

    /// How what is scaled around `pivot` is shown at its place in the picture.
    pub(crate) fn view(&self, pivot: Point) -> NodeView {
        let shown = |at: f32, around: f32, by: f32| around + by + (at - around) * self.to.scale;
        NodeView {
            offset: Point::new(
                shown(pivot.x, self.around.x, self.to.offset.x) - pivot.x,
                shown(pivot.y, self.around.y, self.to.offset.y) - pivot.y,
            ),
            scale: self.to.scale,
            opacity: self.to.opacity,
        }
    }

    /// Whether `node`, which flies, is at its place in the picture.
    pub(crate) fn is_over(&self, node: SceneNodeId, scene: &SceneGraph) -> Option<bool> {
        let (now, to) = (scene.node_view(node)?, self.view(scene.view_pivot(node)?));
        let near = |a: f32, b: f32| (a - b).abs() < 0.5;
        Some(
            scene.node_view_settled(node)
                && near(now.offset.x, to.offset.x)
                && near(now.offset.y, to.offset.y)
                && (now.scale - to.scale).abs() < 1e-3,
        )
    }
}

/// Let what hangs under the view `node`, now around `from`, have its new place around `to` at
/// once, drawn where it is: the view alone brings it there. Places on two screens are far apart,
/// and a place that glided while the scale changes would go there in a wide bow.
pub(crate) fn place_ahead(scene: &mut SceneGraph, node: SceneNodeId, from: Point, to: Point) {
    let (Some(view), Some(pivot)) = (scene.node_view(node), scene.view_pivot(node)) else {
        return;
    };
    let by = Point::new(to.x - from.x, to.y - from.y);
    if by.x.abs() < 0.01 && by.y.abs() < 0.01 && pivot == to {
        return;
    }
    let drawn = |from: f32, pivot: f32| pivot + (from - pivot) * view.scale;
    let shift = Point::new(drawn(from.x, pivot.x) - to.x, drawn(from.y, pivot.y) - to.y);
    let below = scene.get(node).map(|n| n.children.clone());
    for child in below.unwrap_or_default() {
        shift_tree(scene, child, by.x, by.y);
    }
    // It scales around `to` from the next `move_view` on.
    scene.shift_view(node, shift);
}

/// The titles of a group on their way.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StripFlight {
    /// What they hang under until they are there.
    pub(crate) node: SceneNodeId,
    /// The windows of the group wait for their clients, and so do the titles.
    pub(crate) waits: bool,
}

/// Where something was in the last pass.
type Home = (Option<SpaceId>, Option<OutputId>);

/// Where everything was in the last pass with an overview, and the titles that fly.
#[derive(Debug, Clone, Default)]
pub(crate) struct Journeys {
    windows: BTreeMap<WindowId, Home>,
    groups: BTreeMap<GroupId, Home>,
    spaces: BTreeMap<SpaceId, Option<OutputId>>,
    /// Pictures that went to another output with this pass.
    crossed: BTreeSet<SpaceId>,
    strips: BTreeMap<GroupId, StripFlight>,
}

impl Journeys {
    /// Whether the picture of `space` went to another output with this pass. All that was in it
    /// flies there by itself.
    pub(crate) fn crossed(&self, space: SpaceId) -> bool {
        self.crossed.contains(&space)
    }

    /// The nodes of its own.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = SceneNodeId> + '_ {
        self.strips.values().map(|flight| flight.node)
    }

    pub(crate) fn strip(&self, group: GroupId) -> Option<StripFlight> {
        self.strips.get(&group).copied()
    }
}

impl SceneReconciler {
    /// Before the spaces are drawn: let what is in another picture than before leave the old one,
    /// from where it is drawn.
    pub(crate) fn step_journeys(&mut self, desktop: &Desktop, scene: &mut SceneGraph, now_ms: u64) {
        let mut journeys = std::mem::take(&mut self.journeys);
        let in_pictures = desktop.spaces.iter().any(|s| s.picture.is_some());
        if !in_pictures || !self.config.moves() || !self.config.animate_layout {
            for flight in journeys.strips.into_values() {
                ungroup(scene, flight.node);
            }
            return;
        }
        let home = |space: Option<SpaceId>| -> Home {
            (space, space.and_then(|s| desktop.space(s)?.output))
        };
        let is_picture = |space: Option<SpaceId>| {
            (space.and_then(|s| desktop.space(s))).is_some_and(|s| s.picture.is_some())
        };

        journeys.crossed.clear();
        let mut spaces = BTreeMap::new();
        for space in &desktop.spaces {
            let before = journeys.spaces.get(&space.id);
            if space.picture.is_some() && before.is_some_and(|o| *o != space.output) {
                journeys.crossed.insert(space.id);
            }
            spaces.insert(space.id, space.output);
        }
        journeys.spaces = spaces;

        let mut windows = BTreeMap::new();
        let mut groups = BTreeMap::new();
        for item in &desktop.items {
            let now = home(item.space());
            match item {
                Item::Window(p) => {
                    let moved = journeys.windows.get(&p.window).is_some_and(|w| *w != now);
                    if moved && is_picture(p.space) {
                        self.lift_window(p, scene, now_ms);
                    }
                    windows.insert(p.window, now);
                }
                Item::Group(g) => {
                    let moved = journeys.groups.get(&g.id).is_some_and(|w| *w != now);
                    if moved
                        && is_picture(g.space)
                        && !journeys.strips.contains_key(&g.id)
                        && let Some(node) = self.lift_strip(g.id, scene, now_ms)
                    {
                        let flight = StripFlight { node, waits: false };
                        journeys.strips.insert(g.id, flight);
                    }
                    groups.insert(g.id, now);
                }
            }
        }
        journeys.strips.retain(|id, flight| {
            let stays = groups.contains_key(id);
            if !stays {
                ungroup(scene, flight.node);
            }
            stays
        });
        journeys.windows = windows;
        journeys.groups = groups;
        self.journeys = journeys;
    }

    /// Before the titles are drawn: let those that fly go on together with their windows, and end
    /// the flights that are over.
    pub(crate) fn step_strip_flights(
        &mut self,
        desktop: &Desktop,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        if self.journeys.strips.is_empty() {
            return;
        }
        let mut strips = std::mem::take(&mut self.journeys.strips);
        for (index, item) in desktop.items.iter().enumerate() {
            let Item::Group(g) = item else { continue };
            let Some(strip) = strips.get_mut(&g.id) else {
                continue;
            };
            strip.waits =
                (desktop.placements()).any(|p| p.space == g.space && self.waits_to_fly(p.window));
            if strip.waits {
                continue;
            }
            let space = g.space.and_then(|s| desktop.space(s));
            let flight = space.map(|s| Flight::new(scene.root, s));
            let flight = flight.filter(|f| f.is_over(strip.node, scene) == Some(false));
            let around = scene.get(strip.node).map(|n| n.local_rect.center());
            let (Some(flight), Some(around)) = (flight, around) else {
                ungroup(scene, strip.node);
                strips.remove(&g.id);
                continue;
            };
            let bar = bar_of(g);
            let pivot = bar.center();
            place_ahead(scene, strip.node, around, pivot);
            let how = self.spring_for(Motion::Settle);
            scene.move_view(strip.node, flight.view(pivot), pivot, how, now_ms);
            let z = self.height_of(index);
            if let Some(n) = scene.get_mut(strip.node)
                && (n.z_index != z || n.local_rect != bar)
            {
                n.z_index = z;
                n.local_rect = bar;
            }
        }
        self.journeys.strips = strips;
    }
}
