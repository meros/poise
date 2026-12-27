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
//!
//! What flies is drawn at its place as the picture shows it now, and the rest of the way there
//! ([`SceneGraph::move_frame`], [`SceneGraph::move_view_through`]): so it arrives, however the
//! picture moves meanwhile.

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{Desktop, GroupId, Item, Motion, SpaceId};
use poise_math::{Point, Rect};
use poise_scene::{SceneGraph, SceneNodeId};
use poise_types::OutputId;

use crate::edge::bar_of;
use crate::reconciler::{SceneReconciler, ungroup};

/// The titles of a group on their way.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StripFlight {
    /// What they hang under until they are there.
    pub(crate) node: SceneNodeId,
    /// The windows of the group wait for their clients, and so do the titles.
    pub(crate) waits: bool,
    /// Where they are laid out under it.
    pub(crate) bar: Rect,
}

/// Where something was in the last pass.
type Home = (Option<SpaceId>, Option<OutputId>);

/// Where the titles and pictures were in the last pass with an overview, and the titles that fly.
#[derive(Debug, Clone, Default)]
pub(crate) struct Journeys {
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
    /// Before the spaces are drawn: find the pictures that went to another output, and let the
    /// titles that are in another picture than before leave the old one, from where they are drawn.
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

        let mut groups = BTreeMap::new();
        for g in desktop.groups() {
            let now = home(g.space);
            let moved = journeys.groups.get(&g.id).is_some_and(|w| *w != now);
            if moved && let Some(flight) = journeys.strips.get(&g.id) {
                // The picture it flies to is elsewhere at once.
                scene.reparent_view(flight.node, scene.root);
            } else if moved
                && is_picture(g.space)
                && let Some((node, bar)) = self.lift_strip(g.id, scene, now_ms)
            {
                let flight = StripFlight {
                    node,
                    waits: false,
                    bar,
                };
                journeys.strips.insert(g.id, flight);
            }
            groups.insert(g.id, now);
        }
        journeys.strips.retain(|id, flight| {
            let stays = groups.contains_key(id);
            if !stays {
                ungroup(scene, flight.node);
            }
            stays
        });
        journeys.groups = groups;
        self.journeys = journeys;
    }

    /// Before the titles are drawn: let those that fly go on together with their windows, and end
    /// the flights that are over.
    pub(crate) fn step_strip_flights(&mut self, desktop: &Desktop, scene: &mut SceneGraph) {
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
            let bar = bar_of(g);
            let picture = g.space.and_then(|s| self.space_group(s));
            let there = scene.flies_to(strip.node) == picture
                && strip.bar == bar
                && scene.node_view_settled(strip.node);
            let Some(picture) = picture.filter(|_| !there) else {
                ungroup(scene, strip.node);
                strips.remove(&g.id);
                continue;
            };
            let how = self.spring_for(Motion::Settle);
            if strip.bar != bar {
                let scale = scene.node_view(strip.node).map_or(1.0, |v| v.scale);
                let (from, to) = (strip.bar.center(), bar.center());
                let by = Point::new((from.x - to.x) * scale, (from.y - to.y) * scale);
                // The other half of the way is that of the titles among each other.
                let between = Point::new(to.x - from.x, to.y - from.y);
                scene.shift_rects(strip.node, between);
                scene.shift_view(strip.node, by, how);
                strip.bar = bar;
            }
            scene.move_view_through(strip.node, picture, how);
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
