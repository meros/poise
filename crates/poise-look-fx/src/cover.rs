//! Windows that become fullscreen, and that stop being it, in one motion.
//!
//! The desktop says at once what is fullscreen and what that covers ([`Shown::Covered`]). On
//! screen the window still has to get there, so until it does:
//!
//! - what it covers stays drawn, in place and in full, below it: windows, titles and panels;
//! - it is drawn above all of that, on the way back too, until it is in its place;
//! - its border, corners and shadow go as far as the window has come ([`Crossing::dress`]).
//!
//! When the window covers its output and lets nothing through, the rest goes unseen. Through a
//! translucent one it shows, so there it fades out first ([`FADE_MS`]). At rest nothing of this
//! is left: no node is drawn below a fullscreen window, so it can go straight to the display.

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{Desktop, GroupId, Item, Panels, Placement, Shown, SpaceId};
use poise_math::Rect;
use poise_scene::{SceneGraph, SceneNodeId};
use poise_shell::World;
use poise_types::{OutputId, WindowId};

use crate::reconciler::SceneReconciler;

/// How long what lies below a translucent window fades once that covers it.
const FADE_MS: f32 = 120.0;
/// Height of panels below what comes or goes: under anything fullscreen, over all the rest.
const Z_PANELS: i32 = 480;
/// The same where the window is drawn in the group of its space, which is below the tiles.
const Z_PANELS_LOW: i32 = -90;

/// What of a window's frame is drawn: the sizes, and how much of the other parts shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Dress {
    pub(crate) border: f32,
    pub(crate) radius: f32,
    /// Shadow, halo, badge and lines: 1 on a normal window, 0 on a fullscreen one.
    pub(crate) parts: f32,
}

/// A window on its way to fullscreen or back.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Crossing {
    normal: (Rect, Dress),
    full: (Rect, Dress),
    pub(crate) leaving: bool,
}

/// How far apart the edges of two rects are, all four together.
fn apart(a: Rect, b: Rect) -> f32 {
    (a.x - b.x).abs()
        + (a.y - b.y).abs()
        + (a.right() - b.right()).abs()
        + (a.bottom() - b.bottom()).abs()
}

impl Crossing {
    /// The frame of the window where it is `drawn` now. `goal` is the one it is on its way to.
    pub(crate) fn dress(&mut self, goal: Dress, drawn: Rect) -> Dress {
        if self.leaving {
            self.normal.1 = goal;
        } else {
            self.full.1 = goal;
        }
        let way = apart(self.normal.0, self.full.0);
        let full = if way < 1.0 {
            f32::from(!self.leaving)
        } else {
            (1.0 - apart(drawn, self.full.0) / way).clamp(0.0, 1.0)
        };
        let mix = |a: f32, b: f32| a + (b - a) * full;
        let (a, b) = (self.normal.1, self.full.1);
        Dress {
            border: mix(a.border, b.border),
            radius: mix(a.radius, b.radius),
            parts: mix(a.parts, b.parts),
        }
    }

    /// The window is drawn in another space now, where its old place is `dx`, `dy` further.
    pub(crate) fn shift(&mut self, dx: f32, dy: f32) {
        let from = if self.leaving {
            &mut self.full.0
        } else {
            &mut self.normal.0
        };
        from.x += dx;
        from.y += dy;
    }
}

/// What is still drawn below something fullscreen on one output.
#[derive(Debug, Clone, Copy)]
struct Under {
    opacity: f32,
    at_ms: u64,
}

/// What the look keeps of windows that are fullscreen, come to it or leave it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Covers {
    /// In something fullscreen as of the last pass.
    full: BTreeSet<WindowId>,
    full_groups: BTreeSet<GroupId>,
    crossings: BTreeMap<WindowId, Crossing>,
    /// Groups that were fullscreen, while their windows are on the way back.
    leaving_groups: BTreeSet<GroupId>,
    /// Outputs that something fullscreen does not cover yet.
    under: BTreeMap<OutputId, Under>,
    panels: BTreeMap<OutputId, Panels>,
    /// Where a window that crosses into another space was drawn on screen.
    drawn_at: Vec<(WindowId, Rect)>,
}

impl Covers {
    /// Whether something comes, goes, or is still seen below what came.
    pub(crate) fn running(&self) -> bool {
        !self.crossings.is_empty() || !self.under.is_empty() || !self.panels.is_empty()
    }

    pub(crate) fn crossing(&mut self, window: WindowId) -> Option<&mut Crossing> {
        self.crossings.get_mut(&window)
    }

    pub(crate) fn is_crossing(&self, window: WindowId) -> bool {
        self.crossings.contains_key(&window)
    }

    /// Whether a pass that only moves the clock has nothing to draw on `window`.
    pub(crate) fn at_rest(&self, window: WindowId) -> bool {
        !self.is_crossing(window) && (self.under.is_empty() || !self.full.contains(&window))
    }

    fn any_leaving(&self) -> bool {
        self.crossings.values().any(|c| c.leaving)
    }

    /// `item` leaves fullscreen: it stays above everything until it is in its place. So does a
    /// dialog of it, drawn `high` until now.
    pub(crate) fn stays_above(&self, item: &Item, high: impl Fn(WindowId) -> bool) -> bool {
        match item {
            Item::Window(p) => {
                self.crossings.get(&p.window).is_some_and(|c| c.leaving)
                    || (!p.in_fullscreen
                        && p.shown == Shown::Normal
                        && self.any_leaving()
                        && high(p.window))
            }
            Item::Group(g) => self.leaving_groups.contains(&g.id),
        }
    }

    pub(crate) fn panels(&self, output: OutputId) -> Option<Panels> {
        self.panels.get(&output).copied()
    }

    /// Where `window` was drawn on screen before it crossed, once.
    pub(crate) fn take_drawn_at(&mut self, window: WindowId) -> Option<Rect> {
        let at = self.drawn_at.iter().position(|(w, _)| *w == window)?;
        Some(self.drawn_at.swap_remove(at).1)
    }
}

/// Move `id` and what is below it by `dx`, `dy`, also where they are on their way to.
pub(crate) fn shift_tree(scene: &mut SceneGraph, id: SceneNodeId, dx: f32, dy: f32) {
    let Some(node) = scene.get_mut(id) else {
        return;
    };
    node.local_rect.x += dx;
    node.local_rect.y += dy;
    if let Some(spring) = &mut node.anim_rect {
        for (axis, by) in [(&mut spring.x, dx), (&mut spring.y, dy)] {
            axis.value += f64::from(by);
            axis.target += f64::from(by);
        }
    }
    for child in node.children.clone() {
        shift_tree(scene, child, dx, dy);
    }
}

impl SceneReconciler {
    /// Before the spaces change: note where windows are drawn that become fullscreen or stop
    /// being it, as they may go to another space with other coordinates.
    pub(crate) fn note_crossing_places(&mut self, desktop: &Desktop, scene: &SceneGraph) {
        self.covers.drawn_at.clear();
        for p in desktop.placements() {
            if p.in_fullscreen != self.covers.full.contains(&p.window)
                && let Some(group) = self.group_node_for_window(p.window)
                && let Some(rect) = scene.world_bounds(group)
            {
                self.covers.drawn_at.push((p.window, rect));
            }
        }
    }

    /// Work out what comes, goes and is covered, before anything is drawn.
    pub(crate) fn step_covers(
        &mut self,
        desktop: &Desktop,
        world: &World,
        held: &BTreeSet<WindowId>,
        scene: &SceneGraph,
        now_ms: u64,
    ) {
        let mut covers = std::mem::take(&mut self.covers);
        let animates = self.config.animate_layout;
        let on_screen = |p: &Placement| {
            p.shown != Shown::Hidden
                && p.view.is_none_or(|v| v.is_visible())
                && self.space_visible(desktop, p.space, scene)
        };
        // Spaces where something was fullscreen before and is now: a window that opens in there
        // is no news to what is below.
        let already: BTreeSet<Option<SpaceId>> = desktop
            .placements()
            .filter(|p| p.in_fullscreen && covers.full.contains(&p.window) && on_screen(p))
            .map(|p| p.space)
            .collect();
        let mut full = BTreeSet::new();
        // Where something fullscreen arrives.
        let mut arrives: Vec<OutputId> = Vec::new();
        for p in desktop.placements() {
            let was = covers.full.contains(&p.window);
            if p.in_fullscreen {
                full.insert(p.window);
            } else if !was {
                continue;
            }
            let last = self.drawn_place(p.window, scene);
            let shows = on_screen(p);
            let comes = p.in_fullscreen && !was;
            if p.in_fullscreen && shows && (was || !already.contains(&p.space)) {
                let new_on = |rect: Rect| match last {
                    // Fullscreen before too, but not here.
                    Some(last) if was => !last.goal.intersects(rect),
                    _ => comes,
                };
                arrives.extend(
                    world
                        .outputs()
                        .filter(|(_, o)| o.rect.intersects(p.outer) && new_on(o.rect))
                        .map(|(id, _)| id),
                );
            }
            if let Some(c) = covers.crossings.get_mut(&p.window) {
                c.leaving = !p.in_fullscreen;
                if c.leaving {
                    c.normal.0 = p.outer;
                } else {
                    c.full.0 = p.outer;
                }
            } else if p.in_fullscreen != was
                && animates
                && shows
                && let Some(last) = last
            {
                let goal = (p.outer, last.dress);
                covers.crossings.insert(
                    p.window,
                    if comes {
                        Crossing {
                            normal: (last.drawn, last.dress),
                            full: goal,
                            leaving: false,
                        }
                    } else {
                        Crossing {
                            normal: goal,
                            full: (last.goal, last.dress),
                            leaving: true,
                        }
                    },
                );
            }
        }
        covers.full = full;
        covers.crossings.retain(|w, _| {
            desktop.placement(*w).is_some_and(|p| {
                on_screen(p)
                    && self
                        .drawn_place(*w, scene)
                        .is_some_and(|d| !d.settled || !d.drawn.approx_eq(p.outer, 0.5))
            })
        });
        let was_full = std::mem::take(&mut covers.full_groups);
        for g in desktop.groups() {
            if g.in_fullscreen {
                covers.full_groups.insert(g.id);
                covers.leaving_groups.remove(&g.id);
            } else if was_full.contains(&g.id) {
                covers.leaving_groups.insert(g.id);
            }
        }
        if !covers.any_leaving() {
            covers.leaving_groups.clear();
        }

        for output in arrives {
            covers.under.insert(
                output,
                Under {
                    opacity: 1.0,
                    at_ms: now_ms,
                },
            );
        }
        covers.under.retain(|id, under| {
            let Some(output) = world.output(*id) else {
                return false;
            };
            let covering: Vec<&Placement> = desktop
                .placements()
                .filter(|p| {
                    p.in_fullscreen
                        && p.shown == Shown::Normal
                        && p.outer.intersects(output.rect)
                        && on_screen(p)
                })
                .collect();
            if covering.is_empty() {
                return false;
            }
            if !animates {
                // Nothing moves: the window is there as soon as it is drawn at its new size.
                return covering.iter().any(|p| held.contains(&p.window));
            }
            let mut there = true;
            let mut rests = true;
            let mut lets_through = covering.len() > 1;
            for p in &covering {
                let place = self
                    .drawn_place(p.window, scene)
                    .filter(|_| self.is_drawn_whole(p.window));
                let reached = |d: DrawnPlace| {
                    let inside = d.goal.inset(1.0);
                    d.goal.approx_eq(p.outer, 0.5)
                        && d.drawn
                            .intersection(inside)
                            .is_some_and(|i| i.approx_eq(inside, 0.01))
                };
                there &= place.is_some_and(reached);
                rests &= place.is_some_and(|d| reached(d) && d.settled)
                    && !covers.crossings.contains_key(&p.window)
                    && !self.has_active_resize_crossfade(p.window);
                lets_through |= self
                    .surface_for_window(p.window)
                    .and_then(|s| scene.surfaces.get(s))
                    .is_none_or(poise_scene::SurfaceSource::is_translucent);
            }
            let passed = now_ms.saturating_sub(under.at_ms) as f32;
            under.at_ms = now_ms;
            if !there {
                under.opacity = 1.0;
            } else if lets_through {
                under.opacity = (under.opacity - passed / FADE_MS).max(0.0);
            } else if rests {
                under.opacity = 0.0;
            }
            // Something fullscreen is at rest only when all of it is.
            under.opacity > 0.0 || !rests
        });
        self.covers = covers;
    }

    /// How much of something in `space` shows that is `shown` so: a covered one shows as long as
    /// what covers it is not there.
    pub(crate) fn shows(&self, desktop: &Desktop, shown: Shown, space: Option<SpaceId>) -> f32 {
        match shown {
            Shown::Normal => 1.0,
            Shown::Covered => space
                .and_then(|s| desktop.space(s)?.output)
                .and_then(|o| self.covers.under.get(&o))
                .map_or(0.0, |u| u.opacity),
            Shown::Hidden | Shown::Minimised => 0.0,
        }
    }

    /// How much of the blur behind `p` shows. A fullscreen window has none at rest: it goes with
    /// the windows below it.
    pub(crate) fn blur_shows(&self, p: &Placement) -> f32 {
        if !p.plan.states.fullscreen {
            return 1.0;
        }
        p.plan
            .output
            .and_then(|o| self.covers.under.get(&o))
            .map_or(0.0, |u| u.opacity)
    }

    /// After the windows are drawn: how the panels of each output are.
    pub(crate) fn place_panels(&mut self, world: &World, scene: &SceneGraph) {
        let mut panels = BTreeMap::new();
        if self.covers.crossings.is_empty()
            && self.covers.under.is_empty()
            && !self.fullscreen_ghosts().any(|_| true)
        {
            self.covers.panels = panels;
            return;
        }
        for (id, output) in world.outputs() {
            let moving = self.covers.crossings.keys().filter_map(|w| {
                let group = self.group_node_for_window(*w)?;
                scene.world_bounds(group)?.intersection(output.rect)?;
                Some(scene.get(group)?.parent == Some(scene.root))
            });
            let ghosts = self
                .fullscreen_ghosts()
                .filter(|rect| rect.intersects(output.rect))
                .map(|_| true);
            let at_root = moving.chain(ghosts).reduce(|a, b| a && b);
            let under = self.covers.under.get(&id).map(|u| u.opacity);
            if at_root.is_none() && under.is_none() {
                continue;
            }
            panels.insert(
                id,
                Panels::Under {
                    z: if at_root == Some(false) {
                        Z_PANELS_LOW
                    } else {
                        Z_PANELS
                    },
                    opacity: under.unwrap_or(1.0),
                },
            );
        }
        self.covers.panels = panels;
    }
}

/// Where a window is drawn, and where to.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DrawnPlace {
    pub(crate) drawn: Rect,
    /// Where it was last told to go, and the frame it has there.
    pub(crate) goal: Rect,
    pub(crate) dress: Dress,
    pub(crate) settled: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    const NORMAL: Dress = Dress {
        border: 4.0,
        radius: 12.0,
        parts: 1.0,
    };
    const FULL: Dress = Dress {
        border: 0.0,
        radius: 0.0,
        parts: 0.0,
    };

    #[test]
    fn the_frame_goes_as_far_as_the_window_has_come() {
        let (small, all) = (
            Rect::new(100.0, 100.0, 200.0, 200.0),
            Rect::new(0.0, 0.0, 800.0, 600.0),
        );
        let mut c = Crossing {
            normal: (small, NORMAL),
            full: (all, FULL),
            leaving: false,
        };
        assert_eq!(c.dress(FULL, small), NORMAL);
        assert_eq!(c.dress(FULL, all), FULL);
        let half = Rect::new(50.0, 50.0, 500.0, 400.0);
        let on_the_way = c.dress(FULL, half);
        assert!((on_the_way.border - 2.0).abs() < 0.01, "{on_the_way:?}");
        // It turns round there, and nothing of the frame jumps.
        c.leaving = true;
        assert_eq!(c.dress(NORMAL, half), on_the_way);
        assert_eq!(c.dress(NORMAL, small), NORMAL);
    }

    #[test]
    fn a_window_that_has_no_way_to_go_has_its_new_frame_at_once() {
        let all = Rect::new(0.0, 0.0, 800.0, 600.0);
        let mut c = Crossing {
            normal: (all, NORMAL),
            full: (all, FULL),
            leaving: false,
        };
        assert_eq!(c.dress(FULL, all), FULL);
        c.leaving = true;
        assert_eq!(c.dress(NORMAL, all), NORMAL);
    }
}
