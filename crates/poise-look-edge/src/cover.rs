//! Windows that become fullscreen, and that stop being it, in one motion.
//!
//! The desktop says at once what is fullscreen and what that covers ([`Shown::Covered`]). On
//! screen the window still has to get there, so until it does:
//!
//! - the windows and titles it covers fade out in place, below it, as soon as it starts
//!   ([`FADE_MS`]), and back in when it leaves;
//! - the panels it covers stay in full below it until it covers them;
//! - it is drawn above all of that, on the way back too, until it is in its place;
//! - its border, corners and shadow go as far as the window has come ([`Crossing::dress`]).
//!
//! When the window covers its output and lets nothing through, the panels go unseen, and what is
//! below is back at once when it leaves. Through a translucent one all of it shows, so there it
//! fades. At rest nothing of this is left: no node is drawn below a fullscreen window, so it can
//! go straight to the display.

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{Desktop, Group, GroupId, Item, ItemKey, Panels, Placement, Shown, SpaceId};
use poise_math::Rect;
use poise_scene::{SceneGraph, SceneNodeId};
use poise_shell::World;
use poise_types::{OutputId, WindowId};

use crate::reconciler::SceneReconciler;

/// How long what something fullscreen covers takes to fade, out or in.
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

/// Whether `drawn` covers all of `place`, but for a pixel at its edges.
fn fills(drawn: Rect, place: Rect) -> bool {
    let inside = place.inset(1.0);
    drawn
        .intersection(inside)
        .is_some_and(|i| i.approx_eq(inside, 0.01))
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

/// Something that fades out below a fullscreen window, or back in. Eased out both ways, and it
/// can turn round at any opacity.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Shade {
    opacity: f32,
    to: f32,
}

impl Shade {
    fn at(opacity: f32) -> Self {
        Self {
            opacity,
            to: opacity,
        }
    }

    fn running(self) -> bool {
        self.opacity != self.to
    }

    /// On towards `to`. One that rested until now starts with this pass.
    fn step(&mut self, to: f32, passed_ms: f32) {
        if self.running() {
            let part = passed_ms / FADE_MS;
            // Quick first, slow at the end: the distance left is the square of the time left.
            let left = |far: f32| (far.sqrt() - part).max(0.0).powi(2);
            self.opacity = if to < self.opacity {
                left(self.opacity)
            } else {
                1.0 - left(1.0 - self.opacity)
            };
        }
        self.to = to;
    }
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
    under: BTreeMap<OutputId, Shade>,
    /// Windows and titles that fade out below something fullscreen, or back in.
    shades: BTreeMap<ItemKey, Shade>,
    /// The same for the blur behind the windows that are fullscreen themselves, or were.
    blurs: BTreeMap<WindowId, Shade>,
    /// When the last pass was.
    at_ms: u64,
    panels: BTreeMap<OutputId, Panels>,
    /// Where a window that crosses into another space was drawn on screen.
    drawn_at: Vec<(WindowId, Rect)>,
    /// A crossing or a blur ended with this pass: its window is drawn once more, as at rest, and
    /// so is what was drawn above or below it.
    pub(crate) ended: bool,
}

impl Covers {
    /// Whether something comes, goes, or is still seen below what came.
    pub(crate) fn running(&self) -> bool {
        !self.crossings.is_empty()
            || !self.under.is_empty()
            || !self.panels.is_empty()
            || !self.shades.is_empty()
            || !self.blurs.is_empty()
    }

    pub(crate) fn crossing(&mut self, window: WindowId) -> Option<&mut Crossing> {
        self.crossings.get_mut(&window)
    }

    pub(crate) fn is_crossing(&self, window: WindowId) -> bool {
        self.crossings.contains_key(&window)
    }

    /// Whether a pass that only moves the clock has nothing to draw on `window`.
    pub(crate) fn at_rest(&self, window: WindowId) -> bool {
        !self.is_crossing(window) && !self.blurs.contains_key(&window)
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
        let animates = self.config.moves();
        let passed = now_ms.saturating_sub(covers.at_ms) as f32;
        covers.at_ms = now_ms;
        covers.ended = false;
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
        // Outputs that something stops to cover with this pass, and whether nobody saw what is
        // below until now, as it was opaque.
        let uncovered: Vec<(OutputId, bool)> = covers
            .full
            .iter()
            .filter(|w| desktop.placement(**w).is_none_or(|p| !p.in_fullscreen))
            .filter_map(|w| Some((*w, self.drawn_place(*w, scene)?)))
            .flat_map(|(w, d)| {
                let opaque = self.is_drawn_whole(w) && !self.lets_through(w, scene);
                world
                    .outputs()
                    .filter(move |(_, o)| o.rect.intersects(d.goal))
                    .map(move |(id, o)| (id, opaque && fills(d.drawn, o.rect)))
            })
            .collect();
        let unseen_on = |id: OutputId| uncovered.contains(&(id, true));
        self.step_blurs(&mut covers, desktop, held, passed, &on_screen);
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
        let before = covers.crossings.len();
        covers.crossings.retain(|w, _| {
            desktop.placement(*w).is_some_and(|p| {
                on_screen(p)
                    && self
                        .drawn_place(*w, scene)
                        .is_some_and(|d| !d.settled || !d.drawn.approx_eq(p.outer, 0.5))
            })
        });
        covers.ended |= covers.crossings.len() < before;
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
            covers.under.entry(output).or_insert(Shade::at(1.0));
        }
        self.step_shades(
            &mut covers,
            desktop,
            world,
            held,
            scene,
            passed,
            &unseen_on,
            &on_screen,
        );
        // Panels that were hidden below something translucent come back with the windows there.
        for &(id, unseen) in &uncovered {
            if animates && !unseen && !covers.panels.contains_key(&id) {
                covers.under.entry(id).or_insert(Shade::at(0.0));
            }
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
                if !animates || unseen_on(*id) {
                    return false;
                }
                under.step(1.0, passed);
                return under.running();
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
                let reached =
                    |d: DrawnPlace| d.goal.approx_eq(p.outer, 0.5) && fills(d.drawn, d.goal);
                there &= place.is_some_and(reached);
                rests &= place.is_some_and(|d| reached(d) && d.settled)
                    && !covers.crossings.contains_key(&p.window)
                    && !self.has_active_resize_crossfade(p.window);
                lets_through |= self.lets_through(p.window, scene);
            }
            if !there {
                under.step(1.0, passed);
            } else if lets_through {
                under.step(0.0, passed);
            } else if rests {
                *under = Shade::at(0.0);
            }
            // Something fullscreen is at rest only when all of it is.
            under.opacity > 0.0 || !rests
        });
        self.covers = covers;
    }

    /// Whether what is below `window` can be seen through it.
    fn lets_through(&self, window: WindowId, scene: &SceneGraph) -> bool {
        // The picture that is drawn: the engine gives one that closes a surface of its own.
        self.drawn_surface(window, scene)
            .and_then(|s| scene.surfaces.get(s))
            .is_none_or(poise_scene::SurfaceSource::is_translucent)
    }

    /// The blur behind windows that become fullscreen, or stop being it.
    fn step_blurs(
        &self,
        covers: &mut Covers,
        desktop: &Desktop,
        held: &BTreeSet<WindowId>,
        passed: f32,
        on_screen: &impl Fn(&Placement) -> bool,
    ) {
        for p in desktop.placements() {
            let full = p.plan.states.fullscreen;
            let was = covers.full.contains(&p.window);
            // An own node of something that is fullscreen as a whole keeps its blur.
            if p.in_fullscreen != was
                && p.in_fullscreen == full
                && self.was_drawn(p.window)
                && !covers.blurs.contains_key(&p.window)
            {
                covers
                    .blurs
                    .insert(p.window, Shade::at(if full { 1.0 } else { 0.0 }));
            }
        }
        let before = covers.blurs.len();
        covers.blurs.retain(|w, shade| {
            let Some(p) = desktop.placement(*w).filter(|p| on_screen(p)) else {
                return false;
            };
            let to = if p.plan.states.fullscreen { 0.0 } else { 1.0 };
            if !self.config.moves() {
                return to < 1.0 && held.contains(w);
            }
            shade.step(to, passed);
            shade.running()
        });
        covers.ended |= covers.blurs.len() < before;
    }

    /// What something fullscreen covers fades out as soon as that is on its way, and back in when
    /// it goes.
    #[allow(clippy::too_many_arguments)]
    fn step_shades(
        &self,
        covers: &mut Covers,
        desktop: &Desktop,
        world: &World,
        held: &BTreeSet<WindowId>,
        scene: &SceneGraph,
        passed: f32,
        unseen_on: &impl Fn(OutputId) -> bool,
        on_screen: &impl Fn(&Placement) -> bool,
    ) {
        for item in &desktop.items {
            let (seen, unseen) = match item {
                Item::Window(p) => (self.was_drawn(p.window), self.was_under_cover(p.window)),
                Item::Group(g) => {
                    let mut tabs = g.slots.iter().filter_map(|s| s.window);
                    (
                        tabs.clone().any(|w| self.was_drawn(w)),
                        tabs.any(|w| self.was_under_cover(w)),
                    )
                }
            };
            let start = match item.shown() {
                Shown::Covered if seen => 1.0,
                Shown::Normal if unseen => 0.0,
                _ => continue,
            };
            covers.shades.entry(item.key()).or_insert(Shade::at(start));
        }
        if covers.shades.is_empty() {
            return;
        }
        let mut shades = std::mem::take(&mut covers.shades);
        for item in &desktop.items {
            let key = item.key();
            let Some(shade) = shades.get_mut(&key) else {
                continue;
            };
            let space = item.space();
            let output = space.and_then(|s| desktop.space(s)?.output);
            let stays = match item.shown() {
                Shown::Covered if self.space_visible(desktop, space, scene) => {
                    let rect = output.and_then(|o| world.output(o)).map(|o| o.rect);
                    let over = |p: &&Placement| {
                        p.in_fullscreen
                            && p.shown == Shown::Normal
                            && rect.is_some_and(|r| p.outer.intersects(r))
                            && on_screen(p)
                    };
                    let mut over = desktop.placements().filter(over);
                    if self.config.moves() {
                        // A window that opens fades in over all of it, so that waits.
                        let there = |w| {
                            self.drawn_place(w, scene)
                                .filter(|_| self.is_drawn_whole(w))
                        };
                        let mut comes = false;
                        let hidden = over.any(|p| {
                            there(p.window).is_some_and(|d| {
                                comes = true;
                                rect.is_some_and(|r| fills(d.drawn, r))
                                    && !self.lets_through(p.window, scene)
                            })
                        });
                        shade.step(if comes { 0.0 } else { shade.opacity }, passed);
                        !hidden && shade.opacity > 0.0
                    } else {
                        // Nothing moves: it is there as soon as it is drawn at its new size.
                        over.any(|p| held.contains(&p.window))
                    }
                }
                Shown::Normal => {
                    self.config.moves()
                        && self.space_visible(desktop, space, scene)
                        && output.is_none_or(|o| !unseen_on(o))
                        && {
                            shade.step(1.0, passed);
                            shade.running()
                        }
                }
                _ => false,
            };
            if stays {
                covers.shades.insert(key, *shade);
            }
        }
    }

    /// How much of `item` shows: less than all of it while it is `shown` covered by something
    /// fullscreen, or was until just now.
    fn shows(&self, item: ItemKey, shown: Shown) -> f32 {
        let rest = match shown {
            Shown::Normal => 1.0,
            Shown::Covered => 0.0,
            Shown::Hidden | Shown::Minimised => return 0.0,
        };
        self.covers.shades.get(&item).map_or(rest, |s| s.opacity)
    }

    pub(crate) fn window_shows(&self, p: &Placement) -> f32 {
        self.shows(ItemKey::Window(p.window), p.shown)
    }

    pub(crate) fn group_shows(&self, g: &Group) -> f32 {
        self.shows(ItemKey::Group(g.id), g.shown)
    }

    pub(crate) fn item_shows(&self, item: &Item) -> f32 {
        match item {
            Item::Window(p) => self.window_shows(p),
            Item::Group(g) => self.group_shows(g),
        }
    }

    /// How much of the blur behind `p` shows. A fullscreen window has none at rest: it goes with
    /// the windows below it.
    pub(crate) fn blur_shows(&self, p: &Placement) -> f32 {
        let rest = if p.plan.states.fullscreen { 0.0 } else { 1.0 };
        let shade = self.covers.blurs.get(&p.window);
        shade.map_or(rest, |s| s.opacity)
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
    fn a_fade_is_quick_first_and_over_in_time() {
        let mut shade = Shade::at(1.0);
        shade.step(0.0, 5000.0);
        assert_eq!(shade.opacity, 1.0, "it starts with the pass that says so");
        shade.step(0.0, FADE_MS / 2.0);
        assert!((shade.opacity - 0.25).abs() < 1e-4, "{shade:?}");
        shade.step(0.0, FADE_MS / 2.0 + 0.1);
        assert_eq!(shade.opacity, 0.0);
        assert!(!shade.running());
    }

    #[test]
    fn a_fade_turns_round_where_it_is() {
        let mut shade = Shade::at(1.0);
        shade.step(0.0, 0.0);
        shade.step(0.0, 40.0);
        let turned = shade.opacity;
        shade.step(1.0, 1.0);
        assert!(
            shade.opacity > turned && shade.opacity < turned + 0.03,
            "{turned} to {shade:?}"
        );
        shade.step(1.0, FADE_MS);
        assert_eq!(shade.opacity, 1.0);
        assert!(!shade.running());
    }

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
