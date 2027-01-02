//! One window in one frame: where it goes, how it gets there, and what its nodes draw.
//!
//! [`SceneReconciler::reconcile_window`] runs the steps in their order. [`WindowStep`] is what they
//! all read; [`WindowPaint`] is the frame around it.

use poise_desktop::{Desktop, FrameKind, Motion, Placement, Shown, Surroundings};
use poise_math::{Point, Rect};
use poise_scene::{
    Corner, CrossfadeParams, Geometry, Hold, Part, SceneGraph, SceneNodeId, SceneNodeKind,
    Transition,
};
use poise_shell::Edges;
use poise_types::{SurfaceId, WindowId};

use super::nodes::{WindowNodes, shadow_part, update_node_if_changed, write_part};
use super::resize::{ResizeCrossfadeAnim, ResizeKind};
use super::{Coming, OpenAnim, Pop, SceneReconciler, WindowVisualState, shifted, started};
use crate::edge::{EdgeFrame, Place};

/// The content of a window, and what is as large as it.
pub(super) const CONTENT: Part = Part::new(Hold::Inner, Corner::Inner(0.0));

const RING: Part = Part {
    ring: true,
    ..Part::new(Hold::Ring, Corner::Ring(0.0))
};

/// When a window that changes place is hidden: nobody sees it go from the one to the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unseen {
    /// It was behind a tab, and shows in its new place.
    Before,
    /// It shows in its old place, and will be behind a tab.
    After,
}

/// What is true of a window in this frame.
#[derive(Clone, Copy)]
struct WindowStep {
    win: WindowId,
    surface_id: SurfaceId,
    /// What its nodes hang under.
    parent: SceneNodeId,
    /// It goes to its place under this node, above everything.
    flies_to: Option<SceneNodeId>,
    /// Its place waits for clients: it stays where it was drawn.
    held: bool,
    /// Where it goes, or stays while it is held, and what that is drawn as.
    outer: Rect,
    content: Rect,
    goal: Geometry,
    beside: Point,
    base_z: i32,
    visible: bool,
    /// How much of it shows, below something fullscreen that comes or goes.
    shows: f32,
    under_cover: bool,
    /// Its space stays on screen: the window itself went, by a tab or the scratchpad.
    space_stays: bool,
    in_tabbed: bool,
    hidden: bool,
    /// It appears in its new place, or disappears in its old one: it does not go there.
    unseen: Option<Unseen>,
    is_fullscreen: bool,
    is_floating: bool,
    has_buffer: bool,
    has_subsurfaces: bool,
    use_frozen: bool,
    animate_node: bool,
    /// Its picture grows and fades, and its place glides: each has a time of its own.
    opens: bool,
    glides: bool,
    how: Transition,
    rect_size_changed: bool,
    resized_by_key: bool,
    /// What was drawn of it last.
    prev_vis: Option<WindowVisualState>,
}

/// The frame of a window: its blur and shadow.
struct WindowPaint {
    frame: EdgeFrame,
    /// How much shows of what is around it.
    parts: f32,
    opacity: f32,
    has_blur: bool,
    has_shadow: bool,
    shadow: Part,
}

/// What the nodes of a window draw, all but its content.
struct WindowKinds {
    group: SceneNodeKind,
    blur: SceneNodeKind,
    shadow: SceneNodeKind,
    border: SceneNodeKind,
}

/// How far a window that opens or shows has come.
struct Opened {
    /// It waits for its first picture.
    pending: bool,
    pop: Pop,
}

impl SceneReconciler {
    /// Everything of one window in this frame. `height` is where it lies among the others.
    pub(super) fn reconcile_window(
        &mut self,
        desktop: &Desktop,
        p: &Placement,
        height: i32,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let step = self.window_step(desktop, p, height, around, scene);
        let is_new_window = !self.window_nodes.contains_key(&step.win);
        let mut entry = match self.window_nodes.get(&step.win) {
            Some(nodes) => *nodes,
            None => add_window_nodes(&step, scene),
        };
        let WindowStep { win, visible, .. } = step;
        let group = entry.group_node;
        if scene.get(group).and_then(|n| n.parent) != Some(step.parent) {
            if entry.loose {
                scene.reparent_frame(group, step.parent);
            } else {
                scene.reparent(group, step.parent);
            }
        }
        entry.loose &= step.held || step.flies_to.is_some();
        self.window_nodes.insert(win, entry);

        // Held, it is drawn where it was. The pointer moves it also then, and its ring is told
        // apart, but for one that left the space that its place counts from.
        let same = step.prev_vis.is_some_and(|pv| pv.goal == step.goal);
        if !step.held || p.carried.is_some() || !(same || entry.loose) {
            self.place_frame(
                p,
                group,
                (step.goal, step.flies_to),
                step.how,
                scene,
                now_ms,
            );
        }
        let (paint, kinds) = self.window_paint(desktop, p, &step, scene, now_ms);

        // One that was still going comes back from there.
        let gone = (visible.then(|| self.end_hiding(scene, win, step.goal.rect(), now_ms)))
            .flatten()
            .unwrap_or(1.0);

        let opened = self.step_opening(
            (desktop, around),
            p,
            &step,
            entry,
            (is_new_window, gone),
            scene,
            now_ms,
        );
        self.step_resize(&step, entry, scene, now_ms);
        let surface_kind = self.surface_kind(&step, entry, scene, now_ms);
        write_nodes(
            &step,
            &paint,
            kinds,
            surface_kind,
            self.blur_shows(p),
            &opened,
            entry,
            scene,
        );

        // Input is where the window goes, and what is covered has none.
        let covered = p.shown == Shown::Covered;
        let sheet = self.passages.travels(p.space) && step.parent == scene.root;
        let ahead = (!covered && (self.covers.is_crossing(win) || sheet)).then(|| {
            let at = |rect| shifted(rect, step.beside);
            self.geometry(p, at(p.outer), at(p.content))
        });
        scene.hit_frame_at(group, entry.surface_node, ahead);
        if ahead.is_none() {
            scene.set_hit_place(entry.surface_node, covered.then_some(Rect::ZERO));
        }

        // Also one whose ring is still to grow, or not gone yet.
        let framed = step.goal.has_ring() || scene.frame(group).is_some_and(|f| f.has_ring());
        self.window_visuals.insert(
            win,
            WindowVisualState {
                outer: step.outer,
                content: step.content,
                goal: step.goal,
                beside: step.beside,
                space: p.space,
                told_full: step.is_fullscreen,
                carried: p.carried.is_some(),
                last_visible: visible,
                last_hidden: step.hidden,
                space_stayed: step.space_stays,
                last_in_tabbed: step.in_tabbed,
                last_floating: step.is_floating,
                last_base_z: step.base_z,
                had_buffer: step.has_buffer,
                open_pending: opened.pending,
                last_open_scale: opened.pop.scale,
                last_open_alpha: opened.pop.alpha,
                last_shows: step.shows,
                last_parts: paint.parts,
                last_framed: framed,
                under_cover: step.under_cover,
            },
        );

        let place = Place {
            group,
            visible,
            content: step.content,
            framed,
            opacity: paint.opacity,
            parts: paint.parts,
        };
        self.draw_edge_window(scene, p, &paint.frame, &place, around.layer_effects, now_ms);
    }

    /// The geometry of `p` where it is laid out at `outer`, with its content at `content`.
    pub(super) fn geometry(&self, p: &Placement, outer: Rect, content: Rect) -> Geometry {
        let style = &p.frame.style;
        let fullscreen = p.frame.kind == FrameKind::Fullscreen;
        let view = p.view.unwrap_or(poise_desktop::View::REST);
        let pivot = p.carried.unwrap_or(outer.center());
        let scale = f64::from(view.scale);
        let border = f64::from(self.metrics.1.border_width(p.frame.kind, style, p.zoom));
        // On the small copy that the pointer carries the ring keeps its width: it grows outwards.
        let ring = border
            * if p.carried.is_some() {
                f64::from(p.zoom)
            } else {
                scale
            };
        // As round on screen as the others when it is zoomed out.
        let radius = style.corner_radius.unwrap_or(self.config.corner_radius);
        let radius = if fullscreen { 0.0 } else { f64::from(radius) };
        Geometry {
            ring,
            ring_out: ring - border * scale,
            radius: radius / f64::from(p.zoom) * scale,
            pixel: scale / f64::from(p.zoom),
            parts: if fullscreen { 0.0 } else { 1.0 },
            ..Geometry::new(outer, content, view.scale, view.offset, pivot)
        }
    }

    /// Let the window in `group` go to `to`, a place under its parent or the node beside it: with
    /// the pointer, or as `how` says.
    pub(super) fn place_frame(
        &self,
        p: &Placement,
        group: SceneNodeId,
        (to, under): (Geometry, Option<SceneNodeId>),
        how: Transition,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let corner = self.config.corner_exponent;
        if let Some(pivot) = p.carried {
            let by = p.view.map_or(Point::ZERO, |v| v.offset);
            let grip = Point::new(pivot.x + by.x, pivot.y + by.y);
            let how = self.spring_for(Motion::Settle);
            scene.carry_frame(group, to, grip, corner, how, now_ms);
        } else {
            scene.move_frame(group, to, under, corner, how);
        }
    }

    /// Whether `p` has another place than it was drawn with last, and is behind a tab in one of the
    /// two. Another tab of a group has the place of the one before, and just shows.
    pub(super) fn changes_place_unseen(&self, p: &Placement) -> Option<Unseen> {
        let seen = self.window_visuals.get(&p.window)?;
        let hidden = p.shown == Shown::Hidden;
        let stays = p.space.is_some() && p.space == seen.space && p.carried.is_none();
        // To and from fullscreen is a motion of its own.
        let full = p.frame.kind == FrameKind::Fullscreen || seen.goal.parts == 0.0;
        if !stays || full || hidden == seen.last_hidden || p.outer.approx_eq(seen.outer, 0.5) {
            return None;
        }
        Some(if hidden {
            Unseen::After
        } else {
            Unseen::Before
        })
    }

    /// Where the window goes in this frame, and which of its motions run.
    fn window_step(
        &mut self,
        desktop: &Desktop,
        p: &Placement,
        height: i32,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
    ) -> WindowStep {
        let win = p.window;
        let travels = self.passages.travels(p.space);
        let home = p
            .space
            // What is sticky stays with the user: it does not come and go with a workspace.
            .filter(|s| !(p.sticky && self.passages.fades(*s)))
            .and_then(|s| self.space_groups.get(&s).copied())
            .unwrap_or(scene.root);
        let visible = self.placement_visible(desktop, p, scene);
        // Its space stays on screen: the window itself went, by a tab or the scratchpad.
        let space_stays = p
            .space
            .is_none_or(|s| desktop.space(s).is_some_and(|s| s.view.is_visible()));
        let in_tabbed = p.group.is_some();
        // Covers its output alone, and is drawn without any decoration.
        let is_fullscreen = p.frame.kind == FrameKind::Fullscreen;
        let is_floating = p.plan.states.tiled == Edges::NONE && !p.plan.states.fullscreen;
        let prev_vis = self.window_visuals.get(&win).copied();
        // While the engine holds it, or a tiled window of its space, it stays where it was drawn.
        // One that becomes fullscreen, or stops being it, starts at once: its old content
        // goes along until the client has drawn the new one.
        let held = if self.covers.is_crossing(win) {
            self.settle.let_go(win);
            false
        } else {
            let tiled = travels || !is_floating && !is_fullscreen;
            (self.settle).hold(win, p.space, tiled, prev_vis.is_some())
        };
        // While the old layout stays on screen it is in it or not as it was.
        let unseen_place = self.changes_place_unseen(p);
        let waits = prev_vis.filter(|_| held && unseen_place.is_some());
        let visible = match unseen_place {
            Some(Unseen::Before) if held => false,
            Some(Unseen::After) if held => {
                prev_vis.is_some_and(|pv| pv.last_visible)
                    && self.space_visible(desktop, p.space, scene)
            }
            _ => visible,
        };
        let in_tabbed = waits.map_or(in_tabbed, |pv| pv.last_in_tabbed);
        let hidden = waits.map_or(p.shown == Shown::Hidden, |pv| pv.last_hidden);
        let (outer, content) = prev_vis
            .filter(|_| held)
            .map_or((p.outer, p.content), |pv| (pv.outer, pv.content));
        // The strip waits, and this does not: it goes to its place on screen.
        let beside = match prev_vis {
            Some(pv) if held => pv.beside,
            _ if p.carried.is_some() => Point::ZERO,
            _ => self.still_to_go(p.space),
        };
        let goal = self.geometry(p, shifted(outer, beside), shifted(content, beside));
        let goal = match prev_vis {
            // Its ring says what has the focus or asks, and that does not wait.
            Some(pv) if held && p.carried.is_none() => Geometry {
                ring: goal.ring,
                ring_out: goal.ring_out,
                ..pv.goal
            },
            _ => goal,
        };
        // Out of the space it was in, it flies to its place in a picture above all of them, and is
        // in it once it is there: the picture would cut it. Elsewhere it is there right away.
        let nodes = self.window_nodes.get(&win).filter(|n| n.loose);
        let picture = (p.space.and_then(|s| desktop.space(s))).is_some_and(|s| s.picture.is_some());
        let flies_to = nodes
            .filter(|n| {
                let there = scene.frame_through(n.group_node) == Some(home)
                    && !scene.frame_moves(n.group_node);
                picture && self.config.moves() && !there
            })
            .map(|_| home);
        let parent = if flies_to.is_some() || nodes.is_some() && held {
            scene.root
        } else {
            home
        };
        // Held by the pointer (`Follow`) or let go by it (`Jump`): each new place is drawn at
        // once, with everything of the window, for a move as for a resize.
        let placed_anew = prev_vis.is_some_and(|pv| pv.outer != outer || pv.content != content);
        let placed_at_once = placed_anew
            && (matches!(p.motion, Motion::Follow | Motion::Jump) || p.carried.is_some());
        // What nobody sees below something fullscreen is in its place when it shows again.
        let shows = waits.map_or_else(|| self.window_shows(p), |pv| pv.last_shows);
        // A tab that waits for its tile is behind the other one still, not below anything.
        let under_cover = waits.map_or_else(
            || matches!(p.shown, Shown::Covered | Shown::Normal) && shows <= 0.0,
            |pv| pv.under_cover,
        );
        let unseen = under_cover || prev_vis.is_some_and(|pv| pv.under_cover);
        let animate_node = self.config.animate_layout && !placed_at_once && !unseen;
        // Its picture grows and fades, and its place glides: each has a time of its own.
        let opens = animate_node && self.config.open_ms() > 0.0;
        // On a space that comes into sight everything is in its place.
        let glides = animate_node
            && self.config.moves()
            && (nodes.is_some() || p.sticky || !p.space.is_some_and(|s| self.entered.contains(&s)));
        let surface_id = match self.window_surfaces.get(&win) {
            Some(&sid) => sid,
            None => {
                let sid = scene.surfaces.create_surface();
                self.window_surfaces.insert(win, sid);
                self.window_surfaces_rev += 1;
                sid
            }
        };

        let has_buffer = scene
            .surfaces
            .get(surface_id)
            .and_then(|s| s.effective_buffer(false))
            .is_some();
        let has_subsurfaces = scene
            .surfaces
            .get(surface_id)
            .is_some_and(poise_scene::SurfaceSource::has_subsurfaces);
        // A new window is drawn, frame and ring with it, once its client committed (or the
        // settle timeout passed): below the windows that still cover its rect, until they are
        // gone. Decided also while hidden, so a window that opens on a hidden space stops
        // settling.
        let visible = self.settle.reveal(win) && visible;
        let covered = self.settle.is_below(win)
            && !is_floating
            && !is_fullscreen
            && self.covers_shown_tiled(win, parent, goal.rect(), scene);
        // What still shows of the old layout is as high as it was in it.
        let height = waits.map_or(height, |pv| pv.last_base_z);
        let base_z = self.settle.height_below(win, covered).unwrap_or(height);
        let use_frozen = around.held.contains(&win);
        // One that appears has no old picture to go on from.
        let appears = unseen_place == Some(Unseen::Before);
        let rect_size_changed = !appears
            && prev_vis.is_some_and(|pv| {
                (pv.content.w - content.w).abs() > 0.5 || (pv.content.h - content.h).abs() > 0.5
            });
        let resized_by_key = p.motion == Motion::SettleFast && placed_anew;
        let how = if !glides || appears {
            Transition::Jump
        } else if resized_by_key {
            // A key does not hurry a window that still has a way to go for something else.
            let group = self.window_nodes.get(&win).map(|n| n.group_node);
            let runs = group.and_then(|g| scene.frame_spring(g));
            self.fast_unless(runs)
        } else {
            self.spring_for(Motion::Settle)
        };
        WindowStep {
            win,
            surface_id,
            parent,
            flies_to,
            held,
            outer,
            content,
            goal,
            beside,
            base_z,
            visible,
            shows,
            under_cover,
            space_stays,
            in_tabbed,
            hidden,
            unseen: unseen_place,
            is_fullscreen,
            is_floating,
            has_buffer,
            has_subsurfaces,
            use_frozen,
            animate_node,
            opens,
            glides,
            how,
            rect_size_changed,
            resized_by_key,
            prev_vis,
        }
    }

    /// The frame of the window: its border, corners, blur and shadow.
    fn window_paint(
        &mut self,
        desktop: &Desktop,
        p: &Placement,
        step: &WindowStep,
        scene: &SceneGraph,
        now_ms: u64,
    ) -> (WindowPaint, WindowKinds) {
        let WindowStep {
            win,
            surface_id,
            visible,
            is_floating,
            has_subsurfaces,
            ..
        } = *step;
        let style = &p.frame.style;
        let group = self.window_nodes.get(&win).map(|n| n.group_node);
        let now = group.and_then(|g| scene.frame(g)).unwrap_or(step.goal);
        let moving = group.is_some_and(|g| scene.frame_moves(g));

        // A ring, not a filled rectangle: nothing may sit behind a translucent window but
        // the desktop.
        let frame = self.edge_frame(p, desktop, step.goal.ring as f32, moving, visible, now_ms);
        let border_kind = SceneNodeKind::HaloOutline {
            color: frame.ring,
            // As wide as the window has it.
            thickness: 0.0,
            rim_highlight: 0.0,
            heavy: frame.heavy.clone(),
        };

        let mut blur = self.config.blur;
        if let Some(override_blur) = style.blur {
            blur.enabled = override_blur;
        }
        let blur_kind = SceneNodeKind::BackdropBlur {
            surface: surface_id,
            blur,
            // A tiled window has nothing but the desktop behind it, except while tiles move
            // across each other: the scene shows what is under it then.
            xray: blur.xray || !(is_floating || p.carried.is_some()),
        };
        let shadow = frame.shadow;
        let shadow_color = shadow.color_for(p.in_focus);
        let shadow_kind = SceneNodeKind::WindowShadow {
            color: shadow_color,
            blur_radius: shadow.blur_radius,
            offset: shadow.offset,
        };
        let has_shadow = shadow.enabled && shadow_color.a > 0.0;

        let group_kind = SceneNodeKind::Group {
            offscreen_required: has_subsurfaces
                && now.radius > 0.01
                && !self.config.window_corner(now.radius as f32).is_sharp(),
        };
        let paint = WindowPaint {
            frame,
            parts: now.parts as f32,
            // The blur stays whole: what shows through the window is still blurred.
            opacity: style.opacity.unwrap_or(1.0),
            has_blur: blur.is_active(),
            has_shadow,
            shadow: shadow_part(&shadow),
        };
        let kinds = WindowKinds {
            group: group_kind,
            blur: blur_kind,
            shadow: shadow_kind,
            border: border_kind,
        };
        (paint, kinds)
    }

    /// Open / Show / Hide transition state machine (SwayFX PR #48):
    /// - New windows wait until their first buffer commits (correct size from frame 1).
    /// - Tabbed/stacked windows fade in/out at full size without scaling.
    /// - Tiled/floating windows scale + fade smoothly.
    /// - So does one between a place of its own and one behind a tab, where it shows.
    /// - A window shows the way it hides, backwards, and either turns round where it is.
    ///   `gone` is how much of the time to hide it has behind it when it shows.
    /// - One that is put away goes to its mark in the panel, where that says it has one, and
    ///   comes out of it. That is a longer way and takes half as long again.
    #[allow(clippy::too_many_arguments)]
    fn step_opening(
        &mut self,
        (desktop, around): (&Desktop, &Surroundings<'_>),
        p: &Placement,
        step: &WindowStep,
        entry: WindowNodes,
        (is_new_window, gone): (bool, f32),
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> Opened {
        let WindowStep {
            win,
            surface_id,
            visible,
            space_stays,
            in_tabbed,
            is_fullscreen,
            is_floating,
            has_buffer,
            animate_node,
            opens,
            rect_size_changed,
            unseen,
            prev_vis,
            ..
        } = *step;
        let open_duration_ms = self.config.open_ms();
        let close_duration_ms = self.config.close_ms();
        let open_scale_cfg = self.config.open_scale.clamp(0.5, 1.0);
        let mut next_open_pending = prev_vis.is_some_and(|pv| pv.open_pending);
        let hides = animate_node && close_duration_ms > 0.0;
        let open_anim = OpenAnim {
            how: Coming::Opens,
            started_ms: now_ms,
            duration_ms: open_duration_ms,
            fade_only: in_tabbed,
            scale_start: if in_tabbed { 1.0 } else { open_scale_cfg },
            flight: None,
        };
        let flight_ms = close_duration_ms * 1.5;

        if is_new_window {
            if opens {
                if visible && has_buffer {
                    self.open_anims.insert(win, open_anim);
                    next_open_pending = false;
                } else {
                    next_open_pending = true;
                }
            }
        } else if next_open_pending {
            if !opens || rect_size_changed {
                // Already resized before first observed buffer or animations disabled.
                next_open_pending = false;
            } else if visible && has_buffer {
                self.open_anims.insert(win, open_anim);
                next_open_pending = false;
            }
        } else if let Some(pv) = prev_vis {
            // Show / Hide on an already-mapped window (tab switch or scratchpad toggle).
            if !pv.last_visible && visible && hides && has_buffer && !is_fullscreen {
                // Another tab shows in one frame, where the one before was, and what comes into
                // sight with its workspace is there already.
                let was_hidden = pv.space_stayed || pv.space != p.space;
                if is_floating && was_hidden || unseen == Some(Unseen::Before) {
                    let flight = (pv.space.is_none() && is_floating && !in_tabbed)
                        .then(|| self.put_away_mark(desktop, around, win, step.goal.rect()))
                        .flatten();
                    let duration_ms = flight.map_or(close_duration_ms, |_| flight_ms);
                    let shows = OpenAnim {
                        how: Coming::Shows,
                        started_ms: started(now_ms, 1.0 - gone, duration_ms),
                        duration_ms,
                        flight,
                        ..open_anim
                    };
                    self.open_anims.insert(win, shows);
                }
            } else if pv.last_visible
                && !visible
                && space_stays
                && hides
                && pv.had_buffer
                && !is_fullscreen
                && p.shown != Shown::Covered
                && (pv.last_floating || unseen == Some(Unseen::After))
            {
                let prev_open = self.open_anims.remove(&win);
                let flight = (p.space.is_none() && pv.last_floating && !pv.last_in_tabbed)
                    .then(|| self.put_away_mark(desktop, around, win, pv.goal.rect()))
                    .flatten();
                self.try_spawn_hiding_ghost(
                    scene,
                    win,
                    entry,
                    surface_id,
                    pv,
                    prev_open,
                    now_ms,
                    flight.map_or(close_duration_ms, |_| flight_ms),
                    flight,
                );
            }
        }

        let runs = |anim: &OpenAnim| match anim.how {
            Coming::Opens => opens,
            Coming::Shows => hides,
        };
        if !visible || !self.open_anims.get(&win).is_none_or(runs) {
            self.open_anims.remove(&win);
        }

        // Evaluate active Open/Show animation (if any).
        let pop = match self.open_anims.get(&win).copied() {
            Some(anim) => {
                let (pop, done) = anim.eval(now_ms);
                // Another size on the way ends nothing: it would jump to its full size.
                if done {
                    self.open_anims.remove(&win);
                }
                pop
            }
            None => Pop::REST,
        };
        Opened {
            pending: next_open_pending,
            pop,
        }
    }

    /// A size change never stretches (docs/internals/ENGINE_AND_SHELL.md, "Never stretch"): the clip moves
    /// from the old rect to the new one, and the content cross-fades from a snapshot of the old
    /// buffer to the new buffer, each drawn 1:1 at its own size. The fade starts when the client's
    /// new buffer arrives, or when the settle timeout passes for a client that is slow to draw.
    fn step_resize(
        &mut self,
        step: &WindowStep,
        entry: WindowNodes,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let WindowStep {
            win,
            surface_id,
            content,
            visible,
            has_buffer,
            glides,
            rect_size_changed,
            resized_by_key,
            ..
        } = *step;
        // A window going to or from fullscreen changes size like any other: it cross-fades.
        if (!glides || !visible) && self.resize_crossfades.remove(&win).is_some() {
            scene.surfaces.clear_resize_snapshot(surface_id);
        }

        let current_anim_rect = scene
            .get(entry.surface_node)
            .map_or(content, |n| n.local_rect);
        if glides && visible && rect_size_changed && has_buffer {
            if let Some(kind) = ResizeKind::classify(current_anim_rect, content) {
                // Adopt the pre-resize snapshot (reuse existing valid snapshot on rapid
                // mid-flight interruptions if the client hasn't committed a fresh frame yet).
                let running = self.resize_crossfades.get(&win).copied();
                let existing_snap = running.map(|rc| rc.snapshot);
                let cur_commits = scene.surfaces.get(surface_id).map_or(0, |s| s.commit_count);
                // Called back while it fades: it stays at that mix of the two contents until
                // the client has drawn the old size again.
                let back = running.filter(|rc| {
                    let (w, h) = rc.snapshot.logical_size;
                    rc.turned.is_none()
                        && rc.fade_from_ms.is_some()
                        && cur_commits > rc.snapshot.commit_count
                        && (w - content.w).abs() <= 1.0
                        && (h - content.h).abs() <= 1.0
                });
                let turned = back.and_then(|_| scene.surfaces.capture_resize_snapshot(surface_id));
                let from_blend = back.map_or(0.0, |rc| rc.blend(now_ms));
                let snapshot = match existing_snap {
                    Some(snap) if turned.is_some() => Some(snap),
                    Some(snap) if cur_commits == snap.commit_count => Some(snap),
                    _ => scene.surfaces.capture_resize_snapshot(surface_id),
                };
                if let Some(snapshot) = snapshot {
                    let moving = self.config.edge.settings.animation.moving;
                    let ms = moving.map_or(self.config.animation_duration_ms, |t| t.0);
                    let duration_ms = if resized_by_key {
                        // As long as the spring takes.
                        (ms * 0.035).max(5.0)
                    } else {
                        ms.max(80.0)
                    };
                    self.resize_crossfades.insert(
                        win,
                        ResizeCrossfadeAnim {
                            kind,
                            to_rect: content,
                            started_ms: now_ms,
                            duration_ms,
                            snapshot,
                            fade_from_ms: None,
                            from_blend: if turned.is_some() { from_blend } else { 0.0 },
                            turned,
                        },
                    );
                }
            }
        }
    }

    /// What the content draws in this frame: the client's picture, or the cross-fade from the old
    /// one to it.
    fn surface_kind(
        &mut self,
        step: &WindowStep,
        entry: WindowNodes,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> SceneNodeKind {
        let WindowStep {
            win,
            surface_id,
            content,
            use_frozen,
            rect_size_changed,
            ..
        } = *step;
        let mut surface_kind = SceneNodeKind::SurfaceInstance {
            surface: surface_id,
            window: Some(win),
            use_frozen_snapshot: use_frozen,
        };
        if let Some(mut rc) = self.resize_crossfades.get(&win).copied() {
            let anim_settled = !scene.frame_moves(entry.group_node);
            let cur_rect = scene
                .get(entry.surface_node)
                .map_or(content, |n| n.local_rect);
            let waited_ms = now_ms.saturating_sub(rc.started_ms);
            if rc.fade_from_ms.is_none()
                && (rc.new_buffer_arrived(scene.surfaces.get(surface_id))
                    || waited_ms >= self.config.settle_timeout_ms)
            {
                rc.fade_from_ms = Some(now_ms);
                rc.turn();
                self.resize_crossfades.insert(win, rc);
            }
            let fade = rc.fade(now_ms);
            let timed_out =
                (waited_ms as f32) >= self.config.settle_timeout_ms as f32 + rc.duration_ms * 2.5;
            let reached_target = cur_rect.approx_eq(rc.to_rect, 0.5) && anim_settled;
            if (reached_target && !rect_size_changed && fade >= 1.0) || timed_out {
                self.resize_crossfades.remove(&win);
                scene.surfaces.clear_resize_snapshot(surface_id);
            } else {
                let blend = rc.blend(now_ms);
                surface_kind = SceneNodeKind::CrossfadeSurface {
                    surface: surface_id,
                    window: Some(win),
                    params: Box::new(CrossfadeParams {
                        old_buffer: rc.snapshot.buffer,
                        old_src_rect: rc.snapshot.src_rect,
                        old_logical_size: rc.snapshot.logical_size,
                        blend,
                    }),
                };
            }
        }
        surface_kind
    }
}

/// Write the nodes of the window, where they changed.
#[allow(clippy::too_many_arguments)]
fn write_nodes(
    step: &WindowStep,
    paint: &WindowPaint,
    kinds: WindowKinds,
    surface: SceneNodeKind,
    blur_shows: f32,
    opened: &Opened,
    entry: WindowNodes,
    scene: &mut SceneGraph,
) {
    let WindowStep {
        base_z,
        visible,
        shows,
        ..
    } = *step;
    let WindowPaint {
        ref frame,
        parts,
        opacity,
        has_blur,
        has_shadow,
        shadow,
    } = *paint;
    let group = entry.group_node;
    // Its transform and its corners are of its geometry.
    let clip = scene.get(group).and_then(|n| n.clip);
    let alpha = (opened.pop.alpha * shows * frame.shows).clamp(0.0, 1.0);
    update_node_if_changed(scene, group, visible, base_z, alpha, clip, kinds.group);
    scene.fly_frame(group, opened.pop.scale, opened.pop.by);

    let blurs = visible && blur_shows > 0.0 && has_blur;
    let casts = visible && parts > 0.001 && has_shadow;
    let rings =
        visible && frame.ring_opacity > 0.001 && scene.frame(group).is_some_and(|f| f.ring > 0.01);
    // A heavy side lies over the content.
    let ring_z = if frame.heavy.is_some() { 2 } else { 0 };
    let ring_opacity = frame.ring_opacity * opacity;
    for (id, part, visible, z, opacity, kind) in [
        (entry.blur_node, CONTENT, blurs, 0, blur_shows, kinds.blur),
        (
            entry.shadow_node,
            shadow,
            casts,
            0,
            parts * opacity,
            kinds.shadow,
        ),
        (
            entry.border_node,
            RING,
            rings,
            ring_z,
            ring_opacity,
            kinds.border,
        ),
        (entry.surface_node, CONTENT, visible, 1, opacity, surface),
    ] {
        write_part(scene, (group, id), part, visible, z, opacity, None, kind);
    }
}

fn add_window_nodes(step: &WindowStep, scene: &mut SceneGraph) -> WindowNodes {
    let empty = || SceneNodeKind::Group {
        offscreen_required: false,
    };
    let group_node = scene.add_node(step.parent, empty(), step.goal.rect());
    // Of one height inside the WindowGroup, nodes are painted in this order.
    let mut part = |rect| scene.add_node(group_node, empty(), rect);
    WindowNodes {
        group_node,
        blur_node: part(step.content),
        shadow_node: part(step.outer),
        border_node: part(step.outer),
        surface_node: part(step.content),
        loose: false,
    }
}
