//! One window in one frame: where it goes, how it gets there, and what its nodes draw.
//!
//! [`SceneReconciler::reconcile_window`] runs the steps in their order. [`WindowStep`] is what they
//! all read; [`WindowPaint`] is the frame around it.

use poise_desktop::{Desktop, FrameKind, Motion, Placement, Shown, Surroundings, View};
use poise_math::{Corners, Mat4, Point, Rect, SpringConfig, Squircle};
use poise_scene::{
    CrossfadeParams, NodeView, SceneGraph, SceneNodeId, SceneNodeKind, SurfaceId, Transition,
};
use poise_shell::Edges;
use poise_types::WindowId;

use super::nodes::{WindowNodes, set_node_rect, shadow_rect, update_node_if_changed};
use super::resize::{ResizeCrossfadeAnim, ResizeKind};
use super::{OpenAnim, SceneReconciler, WindowVisualState};
use crate::cover::{self, Dress};
use crate::edge::{EdgeFrame, Place, bar_between};
use crate::journey::{Flight, place_ahead};

/// What is true of a window in this frame.
#[derive(Clone, Copy)]
struct WindowStep {
    win: WindowId,
    surface_id: SurfaceId,
    /// What its nodes hang under.
    parent: SceneNodeId,
    flight: Option<Flight>,
    target_rect: Rect,
    content_rect: Rect,
    /// What its rects are laid out for: [`Placement::zoom`], or the last one while it is held.
    zoom: f32,
    base_z: i32,
    visible: bool,
    /// How much of it shows, below something fullscreen that comes or goes.
    shows: f32,
    under_cover: bool,
    /// Its space stays on screen: the window itself went, by a tab or the scratchpad.
    space_stays: bool,
    in_tabbed: bool,
    is_fullscreen: bool,
    is_floating: bool,
    /// It becomes fullscreen, or stops being it.
    crossing: bool,
    has_buffer: bool,
    has_subsurfaces: bool,
    use_frozen: bool,
    animate_node: bool,
    /// Its picture grows and fades, and its rect glides: each has a time of its own.
    opens: bool,
    glides: bool,
    rect_size_changed: bool,
    resized_by_key: bool,
    /// What was drawn of it last.
    prev_vis: Option<WindowVisualState>,
    /// Its space goes to another output.
    travels: bool,
}

/// The frame of a window: its border, corners, blur and shadow.
struct WindowPaint {
    frame: EdgeFrame,
    /// The frame it has where it is going, and the one it has now.
    goal: Dress,
    dress: Dress,
    outer_clip: Option<Squircle>,
    inner_clip: Option<Squircle>,
    ring_clip: Option<Squircle>,
    /// On the small copy the ring keeps its width on screen: it grows outwards.
    ring_out: f32,
    /// The length of one pixel of the screen in the window's own coordinates.
    scale: f32,
    opacity: f32,
    has_blur: bool,
    has_shadow: bool,
    shadow_rect: Rect,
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
    scale: f32,
    alpha: f32,
    just_finished: bool,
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
        let (paint, kinds) = self.window_paint(desktop, p, &step, scene, now_ms);
        let WindowStep {
            win,
            target_rect,
            content_rect,
            visible,
            ..
        } = step;

        let is_new_window = !self.window_nodes.contains_key(&win);
        let mut entry = match self.window_nodes.get(&win) {
            Some(nodes) => *nodes,
            None => {
                let nodes = add_window_nodes(&step, &kinds, paint.shadow_rect, scene);
                self.window_nodes.insert(win, nodes);
                nodes
            }
        };
        // Where the copy that the pointer let go of was drawn last.
        let let_go_at = (entry.carried && p.carried.is_none())
            .then(|| scene.world_bounds(entry.group_node))
            .flatten();
        self.step_view(p, &step, &mut entry, scene, now_ms);
        let group_parent = entry.view_node.unwrap_or(step.parent);
        if scene.get(entry.group_node).and_then(|n| n.parent) != Some(group_parent) {
            scene.reparent(entry.group_node, group_parent);
        }
        // The still space above a strip has other coordinates than the strip: it stays where
        // it was on screen, and goes on from there.
        if let Some(before) = self.covers.take_drawn_at(win)
            && let Some(now) = scene.world_bounds(entry.group_node)
            && let Some(c) = self.covers.crossing(win)
        {
            let (dx, dy) = (before.x - now.x, before.y - now.y);
            if dx.abs() > 0.5 || dy.abs() > 0.5 {
                cover::shift_tree(scene, entry.group_node, dx, dy);
                c.shift(dx, dy);
            }
        }

        // Cancel any hiding ghost for this window if it became visible again (e.g. rapid tab
        // flip).
        if visible {
            self.cancel_hiding_ghost(scene, win);
        }

        let opened = self.step_opening(p, &step, entry, is_new_window, scene, now_ms);
        self.step_resize(&step, entry, scene, now_ms);

        // Pick spring speed: the resize key's, in lockstep, for keyboard `resize grow|shrink`.
        let active_spring = if step.resized_by_key
            || self.resize_crossfades.get(&win).is_some_and(|rc| rc.by_key)
        {
            self.resize_spring()
        } else {
            self.config.spring
        };
        let surface_kind = self.surface_kind(&step, entry, scene, now_ms);
        write_nodes(
            &step,
            &paint,
            kinds,
            self.blur_shows(p),
            &opened,
            entry,
            scene,
        );
        update_node_if_changed(
            scene,
            entry.surface_node,
            visible,
            1,
            paint.opacity,
            None,
            paint.inner_clip,
            Mat4::IDENTITY,
            surface_kind,
        );

        // Animate or snap WindowGroup and primary children in lockstep in unscaled layout
        // space.
        let animate_rect = step.glides && !opened.is_scaling() && !opened.just_finished;
        for (id, rect) in [
            (entry.group_node, target_rect),
            (entry.blur_node, content_rect),
            (entry.shadow_node, paint.shadow_rect),
            (entry.border_node, target_rect.expand(paint.ring_out)),
            (entry.surface_node, content_rect),
        ] {
            set_node_rect(scene, id, rect, animate_rect, active_spring);
        }

        // A strip has other coordinates than what is above it, and places its tiles at once:
        // the copy goes on from where it was.
        if let (Some(before), Some(node)) = (let_go_at, entry.view_node)
            && self.config.animate_layout
            && let Some(now) = scene.world_bounds(entry.group_node)
        {
            let (from, to) = (before.center(), now.center());
            let by = Point::new(from.x - to.x, from.y - to.y);
            if by.x.abs() > 0.5 || by.y.abs() > 0.5 {
                scene.shift_view(node, by);
            }
        }

        // Input is where the window goes, and what is covered has none.
        let hit_place = if p.shown == Shown::Covered {
            Some(Rect::ZERO)
        } else if step.travels && step.parent == scene.root {
            Some(p.content)
        } else {
            step.crossing.then_some(content_rect)
        };
        scene.set_hit_place(entry.surface_node, hit_place);

        self.window_visuals.insert(
            win,
            WindowVisualState {
                last_target_rect: target_rect,
                last_content_rect: content_rect,
                last_zoom: step.zoom,
                last_visible: visible,
                last_in_tabbed: step.in_tabbed,
                last_floating: step.is_floating,
                last_base_z: step.base_z,
                last_outer_clip: paint.outer_clip,
                last_inner_clip: paint.inner_clip,
                had_buffer: step.has_buffer,
                open_pending: opened.pending,
                last_open_scale: opened.scale,
                last_open_alpha: opened.alpha,
                dress: paint.goal,
                last_shows: step.shows,
                under_cover: step.under_cover,
            },
        );

        let place = Place {
            group: entry.group_node,
            visible,
            outer: target_rect,
            content: content_rect,
            border_w: paint.dress.border,
            ring_out: paint.ring_out,
            radius: paint.outer_clip.map_or(0.0, |c| c.radius),
            opacity: paint.opacity,
            parts: paint.dress.parts,
            scale: paint.scale,
            animate: animate_rect,
            spring: active_spring,
        };
        self.draw_edge_window(scene, p, &paint.frame, &place, around.layer_effects, now_ms);
        self.window_nodes.insert(win, entry);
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
        let parent = p
            .space
            // What is sticky stays with the user: it does not come and go with a workspace.
            .filter(|s| !(p.sticky && self.passages.fades(*s)))
            .and_then(|s| self.space_groups.get(&s).copied())
            .unwrap_or(scene.root);
        // Let go over a picture, or moved from another one, it flies there above all of them,
        // and is in it once it is there: the picture would cut it.
        let picture = (p.space.and_then(|s| desktop.space(s))).filter(|s| s.picture.is_some());
        let flight = self.flight(p, picture, parent, scene);
        let parent = flight.map_or(parent, |f| f.above);
        let in_moved_space = parent != scene.root;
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
        let crossing = self.covers.is_crossing(win);
        // While the engine holds it, or a tiled window of its space, it keeps the rect it had.
        // One that becomes fullscreen, or stops being it, starts at once: its old content
        // goes along until the client has drawn the new one.
        let held = if crossing {
            self.settle.let_go(win);
            None
        } else {
            self.settle.hold(
                win,
                p.space,
                travels || !is_floating && !is_fullscreen,
                prev_vis.map(|pv| (pv.last_target_rect, pv.last_content_rect)),
            )
        };
        // Its rects and its zoom only fit together: the old rect at the new zoom is a window that
        // is too small, or too large, for its place.
        let zoom = prev_vis
            .filter(|_| held.is_some() && p.carried.is_none())
            .map_or(p.zoom, |pv| pv.last_zoom);
        let (target_rect, content_rect) = held.unwrap_or((p.outer, p.content));
        // Held by the pointer (`Follow`) or let go by it (`Jump`): each new place is drawn at
        // once, with everything of the window, for a move as for a resize.
        let placed_at_once = (matches!(p.motion, Motion::Follow | Motion::Jump)
            || p.carried.is_some())
            && prev_vis.is_some_and(|pv| pv.last_target_rect != target_rect);
        // What nobody sees below something fullscreen is in its place when it shows again.
        let shows = self.window_shows(p);
        let under_cover = matches!(p.shown, Shown::Covered | Shown::Normal) && shows <= 0.0;
        let unseen = under_cover || prev_vis.is_some_and(|pv| pv.under_cover);
        let animate_node = self.config.animate_layout
            && (!in_moved_space || crossing || picture.is_some() || travels)
            && !placed_at_once
            && !unseen;
        // Its picture grows and fades, and its rect glides: each has a time of its own.
        let opens = animate_node && self.config.open_ms() > 0.0;
        let glides = animate_node && self.config.moves();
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
            && self.covers_shown_tiled(win, parent, target_rect, scene);
        let base_z = self.settle.height_below(win, covered).unwrap_or(height);
        let use_frozen = around.held.contains(&win);
        let rect_size_changed = prev_vis.is_some_and(|pv| {
            (pv.last_content_rect.w - content_rect.w).abs() > 0.5
                || (pv.last_content_rect.h - content_rect.h).abs() > 0.5
        });
        let resized_by_key = p.motion == Motion::SettleFast
            && prev_vis.is_some_and(|pv| pv.last_target_rect != target_rect);
        WindowStep {
            win,
            surface_id,
            parent,
            flight,
            target_rect,
            content_rect,
            zoom,
            base_z,
            visible,
            shows,
            under_cover,
            space_stays,
            in_tabbed,
            is_fullscreen,
            is_floating,
            crossing,
            has_buffer,
            has_subsurfaces,
            use_frozen,
            animate_node,
            opens,
            glides,
            rect_size_changed,
            resized_by_key,
            prev_vis,
            travels,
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
            target_rect,
            visible,
            is_fullscreen,
            is_floating,
            has_subsurfaces,
            ..
        } = *step;
        let style = &p.frame.style;

        let laid_out = Dress {
            border: self.metrics.1.border_width(p.frame.kind, style, p.zoom),
            radius: if is_fullscreen {
                0.0
            } else {
                // As round on screen as the others when it is zoomed out.
                style.corner_radius.unwrap_or(self.config.corner_radius) / p.zoom
            },
            parts: if is_fullscreen { 0.0 } else { 1.0 },
        };
        // Held at another zoom, it keeps the border and corners of that one.
        let goal = (step.prev_vis)
            .filter(|_| step.zoom != p.zoom)
            .map_or(laid_out, |pv| pv.dress);
        let drawn_now = self
            .window_nodes
            .get(&win)
            .and_then(|n| scene.get(n.group_node))
            .map_or(target_rect, |n| n.local_rect);
        let by = self.zoom_left(p, step, scene);
        let dress = match self.covers.crossing(win) {
            Some(c) => c.dress(goal, drawn_now),
            // On its way to another zoom, its border and corners keep their size on screen.
            None => Dress {
                border: goal.border * by,
                radius: goal.radius * by,
                ..goal
            },
        };
        let border_w = dress.border;
        let corner_radius = dress.radius;
        let outer_clip = if corner_radius > 0.01 {
            Some(self.config.window_corner(corner_radius))
        } else {
            None
        };
        let inner_radius = (corner_radius - border_w).max(0.0);
        let inner_clip = if inner_radius > 0.01 {
            // The title bar has the upper corners.
            let barred = bar_between(target_rect, step.content_rect).is_some();
            let corners = if barred {
                Corners::Bottom
            } else {
                Corners::All
            };
            Some(self.config.window_corner(inner_radius).only(corners))
        } else {
            None
        };

        // A ring, not a filled rectangle: nothing may sit behind a translucent window but
        // the desktop.
        let moving = self.window_nodes.get(&win).is_some_and(|n| {
            scene
                .get(n.group_node)
                .and_then(|g| g.anim_rect.as_ref())
                .is_some_and(|s| !s.is_settled())
                || (n.carried && p.carried.is_none())
        });
        let frame = self.edge_frame(p, desktop, goal.border, moving, visible, now_ms);
        // On the small copy the ring keeps its width on screen: it grows outwards.
        let ring_out = match (p.carried, p.view) {
            (Some(_), Some(view)) => border_w * (p.zoom / view.scale.max(0.1) - 1.0),
            _ => 0.0,
        };
        let ring_clip = outer_clip.map(|_| self.config.window_corner(corner_radius + ring_out));
        let border_kind = SceneNodeKind::HaloOutline {
            color: frame.ring,
            thickness: border_w + ring_out,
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
        let shadow_rect = shadow_rect(target_rect, &shadow);

        let group_kind = SceneNodeKind::Group {
            offscreen_required: outer_clip.is_some_and(|c| !c.is_sharp()) && has_subsurfaces,
        };
        let paint = WindowPaint {
            frame,
            goal,
            dress,
            outer_clip,
            inner_clip,
            ring_clip,
            ring_out,
            scale: by / step.zoom,
            // The blur stays whole: what shows through the window is still blurred.
            opacity: style.opacity.unwrap_or(1.0),
            has_blur: blur.is_active(),
            has_shadow,
            shadow_rect,
        };
        let kinds = WindowKinds {
            group: group_kind,
            blur: blur_kind,
            shadow: shadow_kind,
            border: border_kind,
        };
        (paint, kinds)
    }

    /// The zoom that window `p` goes to, as a part of the one it is drawn at now.
    fn zoom_left(&self, p: &Placement, step: &WindowStep, scene: &SceneGraph) -> f32 {
        let Some(nodes) = self.window_nodes.get(&step.win) else {
            return 1.0;
        };
        let starts = step.glides && step.prev_vis.is_some_and(|pv| pv.last_zoom != step.zoom);
        if p.carried.is_some() || !(nodes.zooming || starts) {
            return 1.0;
        }
        // A scale of its own comes on top.
        let own = p.view.map_or(1.0, |v| v.scale) / p.zoom;
        let shown = (nodes.view_node.and_then(|n| scene.node_view(n))).map_or(1.0, |v| v.scale);
        step.zoom * own / shown.max(0.01)
    }

    /// Shown moved or scaled by the WM (`poise_window_scale`, an overview): a view node
    /// between the space and the window group. The client is not told; hits go through
    /// the drawn scene. Back at rest, the group goes back to its space.
    fn step_view(
        &self,
        p: &Placement,
        step: &WindowStep,
        entry: &mut WindowNodes,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let WindowStep {
            win,
            parent,
            flight,
            target_rect,
            zoom,
            base_z,
            prev_vis,
            ..
        } = *step;
        // Held, it is shown as its old zoom shows it.
        let shown = if zoom == p.zoom {
            p.view
        } else {
            let view = p.view.unwrap_or(View::REST);
            Some(View {
                scale: view.scale / p.zoom * zoom,
                ..view
            })
        };
        if entry.view_node.is_some_and(|n| scene.get(n).is_none()) {
            entry.view_node = None;
        }
        let view_at_rest = shown.is_none_or(|v| {
            v.scale == 1.0 && v.offset == poise_math::Point::ZERO && v.opacity == 1.0
        });
        if !view_at_rest && entry.view_node.is_none() {
            // Picked up from a picture, it starts from there.
            let from = (scene.get(entry.group_node).and_then(|n| n.parent))
                .filter(|_| p.carried.is_some())
                .unwrap_or(parent);
            let node = scene.add_node(
                from,
                SceneNodeKind::Group {
                    offscreen_required: false,
                },
                target_rect,
            );
            // A new view starts at rest, so the first change animates from the window as it
            // was.
            scene.move_view(
                node,
                NodeView::REST,
                target_rect.center(),
                Transition::Jump,
                now_ms,
            );
            entry.view_node = Some(node);
        }
        if let Some(node) = entry.view_node {
            if scene.get(node).and_then(|n| n.parent) != Some(parent) {
                if p.carried.is_some() || entry.carried {
                    scene.reparent_view(node, parent);
                } else {
                    scene.reparent(node, parent);
                }
            }
            if let Some(n) = scene.get_mut(node)
                && (n.z_index != base_z || n.local_rect != target_rect)
            {
                n.z_index = base_z;
                n.local_rect = target_rect;
            }
            let view = shown.unwrap_or(View::REST);
            let motion = if shown.is_some() {
                view.motion
            } else if prev_vis.is_some_and(|pv| pv.last_zoom != zoom) {
                // No longer held: the zoom goes as the rect does.
                p.motion
            } else {
                Motion::Settle
            };
            let to = NodeView {
                offset: view.offset,
                scale: view.scale,
                opacity: view.opacity,
            };
            if let Some(pivot) = p.carried {
                entry.carried = true;
                let rest = self.spring_for(Motion::Settle);
                scene.carry_view(node, to, pivot, rest, now_ms);
            } else if entry.carried && self.settle.is_held(win) {
                // Let go, and its new place waits for the clients: so does the copy.
            } else {
                if flight.is_some()
                    && let Some(now) = scene.get(entry.group_node).map(|n| n.local_rect)
                {
                    place_ahead(scene, node, now.center(), target_rect.center());
                }
                let zooms = prev_vis.is_some_and(|pv| pv.last_zoom != zoom);
                if let Some(spring) = self.spring_with_place(step, *entry, motion, scene) {
                    let pivot = target_rect.center();
                    scene.move_view_with_place(node, to, pivot, spring, now_ms);
                    entry.zooming |= zooms;
                    // What the pointer let go of is in its place, also where that is zoomed out.
                    entry.carried &= !scene.node_view_settled(node);
                } else {
                    // Another pivot would move what is drawn scaled.
                    let pivot = (entry.carried && flight.is_none())
                        .then_some(node)
                        .and_then(|n| scene.view_pivot(n))
                        .unwrap_or(target_rect.center());
                    let to = flight.map_or(to, |f| f.view(pivot));
                    scene.move_view(node, to, pivot, self.spring_for(motion), now_ms);
                }
                entry.zooming &= !scene.node_view_settled(node);
                if view_at_rest && flight.is_none() && scene.node_view_settled(node) {
                    entry.unwrap_view(scene);
                }
            }
        }
    }

    /// The spring of the view of a window whose rect glides: the same as that of the rect, so that
    /// the two are one motion on screen. `None`: the view goes by itself, as `motion` says.
    fn spring_with_place(
        &self,
        step: &WindowStep,
        entry: WindowNodes,
        motion: Motion,
        scene: &SceneGraph,
    ) -> Option<SpringConfig> {
        // While it opens, its rect is placed at once.
        if step.flight.is_some() || !step.glides || self.open_anims.contains_key(&step.win) {
            return None;
        }
        let rect_moves = step
            .prev_vis
            .is_some_and(|pv| pv.last_target_rect != step.target_rect)
            || scene
                .get(entry.group_node)
                .and_then(|n| n.anim_rect.as_ref())
                .is_some_and(|s| !s.is_settled());
        if !rect_moves && !matches!(motion, Motion::Settle | Motion::SettleFast) {
            return None;
        }
        // A new size ends the cross-fade of a resize key that still runs.
        let by_key = step.resized_by_key
            || !step.rect_size_changed
                && (self.resize_crossfades.get(&step.win)).is_some_and(|rc| rc.by_key);
        Some(if by_key {
            self.resize_spring()
        } else {
            self.config.spring
        })
    }

    /// Open / Show / Hide transition state machine (SwayFX PR #48):
    /// - New windows wait until their first buffer commits (correct size from frame 1).
    /// - Tabbed/stacked windows fade in/out at full size without scaling.
    /// - Tiled/floating windows scale + fade smoothly.
    fn step_opening(
        &mut self,
        p: &Placement,
        step: &WindowStep,
        entry: WindowNodes,
        is_new_window: bool,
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
            prev_vis,
            ..
        } = *step;
        let open_duration_ms = self.config.open_ms();
        let close_duration_ms = self.config.close_ms();
        let open_scale_cfg = self.config.open_scale.clamp(0.5, 1.0);
        let mut next_open_pending = prev_vis.is_some_and(|pv| pv.open_pending);
        let open_anim = OpenAnim {
            started_ms: now_ms,
            duration_ms: open_duration_ms,
            fade_only: in_tabbed,
            scale_start: if in_tabbed { 1.0 } else { open_scale_cfg },
        };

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
            if !pv.last_visible && visible && opens && has_buffer && !is_fullscreen {
                // Another tab shows in one frame.
                if is_floating {
                    self.open_anims.insert(win, open_anim);
                }
            } else if pv.last_visible
                && !visible
                && space_stays
                && animate_node
                && close_duration_ms > 0.0
                && pv.had_buffer
                && !is_fullscreen
                && p.shown != Shown::Covered
                && pv.last_floating
            {
                let prev_open = self.open_anims.remove(&win);
                self.try_spawn_hiding_ghost(
                    scene,
                    win,
                    entry,
                    surface_id,
                    pv,
                    prev_open,
                    now_ms,
                    close_duration_ms,
                );
            }
        }

        if !opens || !visible {
            self.open_anims.remove(&win);
        }

        // Evaluate active Open/Show animation (if any).
        let mut open_just_finished = false;
        let (open_scale, open_alpha) = if let Some(anim) = self.open_anims.get(&win).copied() {
            let (s, a, done) = anim.eval(now_ms);
            if done || rect_size_changed {
                self.open_anims.remove(&win);
                open_just_finished = done && !rect_size_changed;
                (1.0, 1.0)
            } else {
                (s, a)
            }
        } else {
            (1.0, 1.0)
        };
        Opened {
            pending: next_open_pending,
            scale: open_scale,
            alpha: open_alpha,
            just_finished: open_just_finished,
        }
    }

    /// A size change never stretches (docs/ENGINE_AND_SHELL.md, "Never stretch"): the clip moves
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
            content_rect,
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
            .map_or(content_rect, |n| n.local_rect);
        if glides && visible && rect_size_changed && has_buffer {
            if let Some(kind) = ResizeKind::classify(current_anim_rect, content_rect) {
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
                        && (w - content_rect.w).abs() <= 1.0
                        && (h - content_rect.h).abs() <= 1.0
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
                            to_rect: content_rect,
                            started_ms: now_ms,
                            duration_ms,
                            snapshot,
                            by_key: resized_by_key,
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
            content_rect,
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
            let anim_settled = scene
                .get(entry.surface_node)
                .and_then(|n| n.anim_rect.as_ref())
                .is_none_or(|s| s.is_settled());
            let cur_rect = scene
                .get(entry.surface_node)
                .map_or(content_rect, |n| n.local_rect);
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
                        // What one buffer leaves uncovered takes the old content's edge
                        // colour.
                        edge_fill_color: rc.snapshot.edge_color,
                        edge_fill_alpha: 1.0,
                    }),
                };
            }
        }
        surface_kind
    }
}

impl Opened {
    fn is_scaling(&self) -> bool {
        (self.scale - 1.0).abs() > 1e-4
    }
}

/// Write the group and what is around the content, where it changed.
fn write_nodes(
    step: &WindowStep,
    paint: &WindowPaint,
    kinds: WindowKinds,
    blur_shows: f32,
    opened: &Opened,
    entry: WindowNodes,
    scene: &mut SceneGraph,
) {
    let WindowStep {
        target_rect,
        base_z,
        visible,
        shows,
        ..
    } = *step;
    let WindowPaint {
        ref frame,
        dress,
        outer_clip,
        inner_clip,
        ring_clip,
        opacity,
        has_blur,
        has_shadow,
        ..
    } = *paint;
    let effective_alpha = (opened.alpha * shows).clamp(0.0, 1.0);
    let group_transform = if opened.is_scaling() {
        Mat4::scale_around(opened.scale, opened.scale, target_rect.center())
    } else {
        Mat4::IDENTITY
    };
    // Update unified WindowGroup (transform, shared opacity, z_index, squircle clip).
    // A space that shows moved carries the output's clip.
    update_node_if_changed(
        scene,
        entry.group_node,
        visible,
        base_z,
        effective_alpha,
        None,
        outer_clip,
        group_transform,
        kinds.group,
    );

    let want_blur_visible = visible && blur_shows > 0.0 && has_blur;
    update_node_if_changed(
        scene,
        entry.blur_node,
        want_blur_visible,
        0,
        blur_shows,
        None,
        inner_clip,
        Mat4::IDENTITY,
        kinds.blur,
    );
    let want_shadow_visible = visible && dress.parts > 0.001 && has_shadow;
    update_node_if_changed(
        scene,
        entry.shadow_node,
        want_shadow_visible,
        0,
        dress.parts * opacity,
        None,
        outer_clip,
        Mat4::IDENTITY,
        kinds.shadow,
    );
    update_node_if_changed(
        scene,
        entry.border_node,
        visible && dress.border > 0.01 && frame.ring_opacity > 0.001,
        // A heavy side lies over the content.
        if frame.heavy.is_some() { 2 } else { 0 },
        frame.ring_opacity * opacity,
        None,
        ring_clip,
        Mat4::IDENTITY,
        kinds.border,
    );
}

fn add_window_nodes(
    step: &WindowStep,
    kinds: &WindowKinds,
    shadow_rect: Rect,
    scene: &mut SceneGraph,
) -> WindowNodes {
    let group_node = scene.add_node(step.parent, kinds.group.clone(), step.target_rect);
    // Of one height inside the WindowGroup, nodes are painted in this order.
    let blur_node = scene.add_node(group_node, kinds.blur.clone(), step.content_rect);
    let shadow_node = scene.add_node(group_node, kinds.shadow.clone(), shadow_rect);
    let border_node = scene.add_node(group_node, kinds.border.clone(), step.target_rect);
    let surface_node = scene.add_node(
        group_node,
        SceneNodeKind::SurfaceInstance {
            surface: step.surface_id,
            window: Some(step.win),
            use_frozen_snapshot: step.use_frozen,
        },
        step.content_rect,
    );
    WindowNodes {
        group_node,
        blur_node,
        shadow_node,
        border_node,
        surface_node,
        view_node: None,
        carried: false,
        zooming: false,
    }
}
