//! Where a space starts that comes into sight, and how what is seen goes on when another
//! arrangement shows the spaces.
//!
//! A space has a place on the screen only while something of it is seen. The group node of one that
//! has faded out, or that an overview left beside the screen, may still be on its way somewhere:
//! that says nothing about where the space comes from next. There are two cases, and
//! [`SceneReconciler::enter`] is the only place that tells them apart:
//!
//! - **It is seen.** It goes on from where it is drawn, whoever shows it now.
//! - **It is not.** It starts where the arrangement that shows it says ([`Space::enter_from`]), or
//!   a little below its place when nothing says it.
//!
//! Within one arrangement ([`Desktop::arrangement`]) a space beside the screen keeps its place: the
//! row, the grid and the spaces of a swipe are one thing that is larger than the screen, and it
//! moves as a whole.

use poise_desktop::{Desktop, Motion, Shown, Space, View};
use poise_scene::{NodeView, SceneGraph, SceneNodeId, Transition};
use poise_shell::World;

use super::SceneReconciler;
use crate::passage::{self, Part};

/// Nobody sees a space that is fainter than this.
const SEEN: f32 = 0.02;

pub(crate) const fn node_view(view: View) -> NodeView {
    NodeView {
        offset: view.offset,
        scale: view.scale,
        opacity: view.opacity,
    }
}

/// Whether something of so faint a thing is seen.
pub(crate) fn is_seen(view: NodeView) -> bool {
    view.opacity > SEEN
}

/// Whether a window of `space` would be on its screen in `view`.
fn is_on_screen(desktop: &Desktop, world: &World, space: &Space, view: NodeView) -> bool {
    let output = space.output.and_then(|o| world.output(o));
    let screen = output.map_or(space.clip, |o| o.rect);
    let camera = View {
        offset: view.offset,
        scale: view.scale,
        ..View::REST
    }
    .camera(space.pivot);
    desktop
        .placements()
        .filter(|p| p.space == Some(space.id) && p.shown == Shown::Normal)
        .filter_map(|p| camera.rect_to_screen(p.place()).intersection(screen))
        .any(|r| r.w > 1.0 && r.h > 1.0)
}

/// Where `space` starts when it comes into sight.
fn entry(space: &Space, part: Option<Part>) -> NodeView {
    let from = match (part, space.enter_from) {
        (Some(Part::Rises), _) => passage::below(space),
        (_, Some(from)) => from,
        (_, None) if passage::shows_plainly(space) => passage::below(space),
        (_, None) => View {
            opacity: 0.0,
            ..space.view
        },
    };
    node_view(from)
}

impl SceneReconciler {
    /// Whether another arrangement shows the spaces than in the last pass.
    pub(crate) const fn is_rearranged(&self, desktop: &Desktop) -> bool {
        self.arrangement != desktop.arrangement
    }

    /// Whether something of `space` was on the screen until now.
    pub(crate) fn is_in_sight(
        &self,
        desktop: &Desktop,
        world: &World,
        space: &Space,
        scene: &SceneGraph,
    ) -> bool {
        let group = self.space_group(space.id);
        match group.and_then(|g| scene.node_view(g)) {
            Some(view) => is_seen(view) && is_on_screen(desktop, world, space, view),
            None => self.was_at_rest(space),
        }
    }

    /// Whether `space` was shown whole and in its place, which needs no group.
    fn was_at_rest(&self, space: &Space) -> bool {
        let seen = self.spaces_seen.get(&space.id);
        seen.is_some_and(|s| s.visible && s.plain.is_some())
    }

    /// Before `space` goes to `target` in its `group`: put it where it starts, unless it goes on
    /// from where it is seen. Returns how it goes there, which is `how` but for what another
    /// arrangement takes over on its way. `new`: it had no group until now.
    pub(super) fn enter(
        &mut self,
        (desktop, world): (&Desktop, &World),
        (space, target): (&Space, View),
        (group, new): (SceneNodeId, bool),
        how: Transition,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> Transition {
        let part = self.passages.part(space.id);
        if !target.is_visible() && part != Some(Part::Sinks) {
            self.returning.remove(&space.id);
            return how;
        }
        let seen = self.spaces_seen.get(&space.id).copied();
        let rearranged = self.is_rearranged(desktop);
        // What sinks was seen when it began.
        let comes = rearranged || !seen.is_some_and(|s| s.visible);
        if new || comes && part != Some(Part::Sinks) {
            let in_sight = if new {
                self.was_at_rest(space)
            } else {
                self.is_in_sight(desktop, world, space, scene)
            };
            let put = |scene: &mut SceneGraph, view| {
                scene.move_view(group, view, space.pivot, Transition::Jump, now_ms);
            };
            let on_its_way = in_sight && !new && !scene.node_view_settled(group);
            // What was hidden does not pop up in the middle of the screen.
            let mut fades = false;
            if !in_sight {
                let from = entry(space, part);
                fades = rearranged && seen.is_some() && is_on_screen(desktop, world, space, from);
                let opacity = if fades { 0.0 } else { from.opacity };
                put(scene, NodeView { opacity, ..from });
                self.entered.insert(space.id);
            } else if new {
                let offset = seen.and_then(|s| s.plain).unwrap_or_default();
                put(
                    scene,
                    NodeView {
                        offset,
                        ..NodeView::REST
                    },
                );
            }
            if rearranged && (in_sight || fades) {
                match target.motion {
                    // The WM has it again.
                    Motion::Jump => {
                        self.returning.insert(space.id);
                        return self.spring_for(Motion::Settle);
                    }
                    // Fingers have it from the next step on, and it gets into the hand meanwhile.
                    Motion::Follow if on_its_way || fades => {
                        return self.spring_for(Motion::Settle);
                    }
                    _ => {}
                }
            }
        }
        if target.motion == Motion::Jump && self.returning.contains(&space.id) {
            if !scene.node_view_settled(group) {
                return self.spring_for(Motion::Settle);
            }
            self.returning.remove(&space.id);
        }
        how
    }

    /// Where `space` fades out, when it is hidden at once and something of it is still seen: an
    /// arrangement that showed it was given up.
    pub(super) fn fades_where_it_is(
        &self,
        desktop: &Desktop,
        world: &World,
        space: &Space,
        scene: &SceneGraph,
    ) -> Option<View> {
        let hides = !space.view.is_visible() && space.view.motion == Motion::Jump;
        if !hides || !self.config.moves() || !self.space_groups.contains_key(&space.id) {
            return None;
        }
        let seen = self.spaces_seen.get(&space.id)?;
        let output = space.output.filter(|o| seen.output == Some(*o))?;
        world.output(output)?;
        let view = View {
            opacity: 0.0,
            motion: Motion::Settle,
            ..seen.to
        };
        (self.is_in_sight(desktop, world, space, scene)).then_some(view)
    }
}
