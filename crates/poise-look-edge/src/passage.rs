//! A workspace takes the place of another one: it goes to another output while it shows
//! (`move workspace to output`), or the user switches to it.
//!
//! A move to another output is one motion of three parts, and only what the user moved crosses from screen to screen:
//!
//! - The workspace itself **travels**, as one sheet above everything else.
//! - What the output it goes to showed until now **sinks**: it stays on its screen, steps back a
//!   little and fades out below what arrives.
//! - What the output it left shows instead **rises**: the same the other way round, as it was
//!   below all the time.
//!
//! All three start in the same frame, when the clients of the workspace have drawn their new
//! sizes, and run on the same spring. Until then the screens stay as they were. The wallpaper and
//! the panels stand still. An output that has nothing below shows its wallpaper.
//!
//! A switch is the same without the part that travels: what showed sinks, and what shows now rises
//! in its place. Neither has a side that it comes from or goes to, so no workspace is to the left
//! or right of another one. Only fingers move them sideways, and what a swipe has brought in is
//! there already.
//!
//! The desktop is state, so it does not say that a workspace was moved or switched to. The look
//! sees it: a space that showed on one output shows on another one, or does not show any more.

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{Desktop, Motion, Space, SpaceId, View};
use poise_math::Point;
use poise_scene::SceneGraph;
use poise_shell::World;
use poise_types::{OutputId, WindowId};

use crate::reconciler::SceneReconciler;

/// How large a workspace is drawn that is all the way below another one.
const BELOW_SCALE: f32 = 0.94;

/// What a space does in the passage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    Travels,
    Sinks,
    Rises,
}

#[derive(Debug, Clone, Copy)]
struct Passage {
    part: Part,
    /// `false`: it waits for the clients of what travels, and is drawn as it was.
    runs: bool,
}

/// The spaces that take part in a passage now.
#[derive(Debug, Clone, Default)]
pub(crate) struct Passages {
    spaces: BTreeMap<SpaceId, Passage>,
    /// One ended with this pass: its windows are drawn once more, as at rest.
    pub(crate) ended: bool,
}

impl Passages {
    pub(crate) fn part(&self, space: SpaceId) -> Option<Part> {
        self.spaces.get(&space).map(|p| p.part)
    }

    pub(crate) fn travels(&self, space: Option<SpaceId>) -> bool {
        space.is_some_and(|s| self.part(s) == Some(Part::Travels))
    }

    pub(crate) fn sinks(&self, space: Option<SpaceId>) -> bool {
        space.is_some_and(|s| self.part(s) == Some(Part::Sinks))
    }

    /// Whether `space` comes or goes on its own output.
    pub(crate) fn fades(&self, space: SpaceId) -> bool {
        matches!(self.part(space), Some(Part::Sinks | Part::Rises))
    }

    /// Whether `space` is drawn as it was until all parts may start.
    pub(crate) fn waits(&self, space: SpaceId) -> bool {
        self.spaces.get(&space).is_some_and(|p| !p.runs)
    }

    /// The spaces that travel as soon as their clients are ready.
    pub(crate) fn waiting_travellers(&self) -> impl Iterator<Item = SpaceId> + '_ {
        let waiting = |p: &Passage| p.part == Part::Travels && !p.runs;
        self.spaces
            .iter()
            .filter(move |(_, p)| waiting(p))
            .map(|(id, _)| *id)
    }
}

/// `space` all the way below another one: a little smaller, and not to be seen.
pub(crate) fn below(space: &Space) -> View {
    let offset = space.view.offset;
    View {
        // A strip is scrolled by its offset, which counts after the scale.
        offset: Point::new(offset.x * BELOW_SCALE, offset.y * BELOW_SCALE),
        scale: BELOW_SCALE,
        opacity: 0.0,
        motion: Motion::Settle,
    }
}

/// `space` whole and in its place, wherever its strip is scrolled to.
pub(crate) fn whole(space: &Space) -> View {
    View {
        opacity: 1.0,
        motion: Motion::Settle,
        ..space.view
    }
}

/// Neither an overview nor a switcher shows it in another way.
fn is_plain(space: &Space) -> bool {
    space.picture.is_none() && space.view.scale == 1.0
}

pub(crate) fn shows_plainly(space: &Space) -> bool {
    is_plain(space) && space.view.opacity == 1.0
}

impl SceneReconciler {
    /// Before the spaces are drawn: end the passages that have arrived or that something else
    /// took over, find new ones, and let them start once nothing of what travels is `held`.
    pub(crate) fn step_passages(
        &mut self,
        desktop: &Desktop,
        world: &World,
        held: &BTreeSet<WindowId>,
        scene: &SceneGraph,
        now_ms: u64,
    ) {
        let mut passages = std::mem::take(&mut self.passages);
        let before = passages.spaces.len();
        let moves = self.config.moves();
        passages.spaces.retain(|id, p| {
            let Some(space) = desktop.space(*id).filter(|_| moves) else {
                return false;
            };
            // It shows again before it was out of sight: the same way back.
            if p.part == Part::Sinks && shows_plainly(space) && space.view.motion == Motion::Jump {
                p.part = Part::Rises;
            }
            let holds = match p.part {
                Part::Sinks => is_plain(space) && !space.view.is_visible(),
                Part::Travels | Part::Rises => shows_plainly(space),
            };
            holds && !(p.runs && self.has_arrived(desktop, *id, p.part, scene, now_ms))
        });
        passages.ended = passages.spaces.len() < before;
        if moves {
            self.find_passages(desktop, world, &mut passages);
            self.find_switches(desktop, world, scene, &mut passages);
        }
        let waits = !held.is_empty()
            && passages.waiting_travellers().any(|id| {
                desktop
                    .placements()
                    .any(|p| p.space == Some(id) && held.contains(&p.window))
            });
        if !waits {
            passages.spaces.values_mut().for_each(|p| p.runs = true);
        }
        self.passages = passages;
    }

    fn find_passages(&self, desktop: &Desktop, world: &World, passages: &mut Passages) {
        // From which output to which.
        let mut ways: Vec<(OutputId, OutputId)> = Vec::new();
        let mut add = |id, part| {
            let passage = Passage { part, runs: false };
            passages.spaces.insert(id, passage);
        };
        for space in desktop.spaces.iter().filter(|s| shows_plainly(s)) {
            if let Some(from) = self.last_shown_on(space.id)
                && let Some(to) = space.output
                && from != to
                // Not one that was unplugged: nothing leaves a screen that is gone.
                && world.output(from).is_some()
                && world.output(to).is_some()
            {
                ways.push((from, to));
                add(space.id, Part::Travels);
            }
        }
        if ways.is_empty() {
            return;
        }
        for space in desktop.spaces.iter().filter(|s| is_plain(s)) {
            let Some(output) = space.output else { continue };
            let showed = self.last_shown_on(space.id);
            if showed == Some(output)
                && !space.view.is_visible()
                && ways.iter().any(|(_, to)| *to == output)
            {
                add(space.id, Part::Sinks);
            } else if showed.is_none()
                && shows_plainly(space)
                && ways.iter().any(|(from, _)| *from == output)
            {
                add(space.id, Part::Rises);
            }
        }
    }

    /// What the user switched from sinks, and what they switched to rises. Nothing has to wait:
    /// both have their size.
    ///
    /// When an arrangement was given up for another workspace than it went to, there is no space
    /// that showed in its place, but what shows now rises as well.
    fn find_switches(
        &self,
        desktop: &Desktop,
        world: &World,
        scene: &SceneGraph,
        passages: &mut Passages,
    ) {
        let left: Vec<_> = self
            .gone_from_view(desktop)
            .filter(|(_, output)| world.output(*output).is_some())
            .collect();
        let given_up = self.is_rearranged(desktop) && desktop.arrangement == 0;
        if left.is_empty() && !given_up {
            return;
        }
        for space in desktop.spaces.iter().filter(|s| is_plain(s)) {
            let on = |output| space.output == Some(output);
            let part = if left.iter().any(|&(id, o)| id == space.id && on(o)) {
                Part::Sinks
            } else if shows_plainly(space)
                && (self.last_shown_on(space.id).is_none()
                    || self.is_rearranged(desktop)
                        && !self.is_in_sight(desktop, world, space, scene))
                && (left.iter().any(|&(_, o)| on(o)) || given_up && self.is_known(space.id))
            {
                Part::Rises
            } else {
                continue;
            };
            let passage = Passage { part, runs: true };
            passages.spaces.entry(space.id).or_insert(passage);
        }
    }

    /// Whether nothing of a passage that runs moves any more.
    fn has_arrived(
        &self,
        desktop: &Desktop,
        id: SpaceId,
        part: Part,
        scene: &SceneGraph,
        now_ms: u64,
    ) -> bool {
        self.space_settled(id, scene)
            && self
                .space_clip(id)
                .is_none_or(|clip| !scene.rect_moves(clip))
            && (part != Part::Travels
                || desktop
                    .placements()
                    .filter(|p| p.space == Some(id))
                    .all(|p| {
                        self.group_node_for_window(p.window)
                            .is_none_or(|group| !scene.frame_moves(group))
                            && !self.still_resizes(p.window, scene, now_ms)
                    }))
    }
}
