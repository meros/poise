//! What shows for a moment above the windows: where something will land, what is selected, and
//! the size while it changes.

use std::collections::BTreeMap;

use poise_desktop::{
    Desktop, Item, Motion, Preview, PreviewKind, Resize, SeamMark, Seams, Selection,
};
use poise_math::{LinearRgba, Point, Rect, SpringConfig, Srgba};
use poise_scene::{NodeView, SceneGraph, SceneNodeId, Transition};
use poise_types::{LayerEffects, StyledPart};

use super::brush::{Draw, Pane, TagNodes, remove_tag};
use super::palette::{fill, outside_line, paint};
use super::{BLACK, GROUP, PILL_RADIUS};
use crate::SceneReconciler;
use crate::reconciler::remove_aux_node;

/// How dark that place is.
const WELL: f32 = 0.55;

/// The height of the place a carried tile left: below the lowest tile, above the wallpaper.
const Z_WELL: i32 = 9;

/// How long the size shows after the last press of a resize key.
const RESIZE_TAG_MS: u64 = 600;

/// How long the pointer is on an edge between tiles before its mark shows: one that only crosses
/// it leaves nothing behind.
const REST_MS: u64 = 80;

/// Something drawn beside the windows that fades in and out: a group node, and what is in it.
#[derive(Debug, Clone, Default)]
pub(super) struct Panel {
    pub(super) group: Option<SceneNodeId>,
    pane: Pane,
    solids: [Option<SceneNodeId>; 6],
    tag: TagNodes,
}

impl Panel {
    /// The group node under `parent` at height `z`, on its way to show.
    fn show(
        &mut self,
        scene: &mut SceneGraph,
        parent: SceneNodeId,
        rect: Rect,
        z: i32,
        fade: Transition,
        now_ms: u64,
    ) -> SceneNodeId {
        if self.group.is_none_or(|g| scene.get(g).is_none()) {
            *self = Self::default();
            let group = scene.add_node(parent, GROUP, rect);
            let away = NodeView {
                opacity: 0.0,
                ..NodeView::REST
            };
            scene.move_view(group, away, rect.center(), Transition::Jump, now_ms);
            self.group = Some(group);
        }
        let group = self.group.expect("made above");
        if scene.get(group).and_then(|n| n.parent) != Some(parent) {
            scene.reparent(group, parent);
        }
        if let Some(n) = scene.get_mut(group)
            && (n.z_index != z || n.local_rect != rect)
        {
            n.z_index = z;
            n.local_rect = rect;
        }
        scene.move_view(group, NodeView::REST, rect.center(), fade, now_ms);
        group
    }

    /// Fade out, and go once that is done. Returns whether it is gone.
    fn hide(&mut self, scene: &mut SceneGraph, fade: Transition, now_ms: u64) -> bool {
        let Some(group) = self.group else {
            return true;
        };
        let Some(center) = scene.get(group).map(|n| n.local_rect.center()) else {
            *self = Self::default();
            return true;
        };
        let away = NodeView {
            opacity: 0.0,
            ..NodeView::REST
        };
        scene.move_view(group, away, center, fade, now_ms);
        if scene.node_view_settled(group) {
            scene.remove_node(group);
            *self = Self::default();
            return true;
        }
        false
    }
}

impl SceneReconciler {
    /// How a panel fades in and out.
    fn panel_fade(&self) -> Transition {
        if self.config.moves() {
            Transition::Spring(SpringConfig::critically_damped(
                (self.config.spring.stiffness * 2.0).max(1.0),
            ))
        } else {
            Transition::Jump
        }
    }

    /// How the preview of a drop goes to another target.
    fn preview_spring(&self) -> Option<SpringConfig> {
        match self.pick_spring() {
            Transition::Spring(spring) => Some(spring),
            _ => None,
        }
    }

    /// Everything that is drawn beside the windows and their titles.
    pub(crate) fn draw_edge_panels(
        &mut self,
        desktop: &Desktop,
        glass: &BTreeMap<String, LayerEffects>,
        bounds: impl Fn(Rect) -> Rect,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        self.draw_edge_previews(desktop, glass, scene, now_ms);
        self.draw_edge_selection(desktop, desktop.selection, scene, now_ms);
        self.draw_edge_resize(desktop, glass, &bounds, scene, now_ms);
        self.draw_edge_seams(desktop, glass, bounds, scene, now_ms);
    }

    /// Where something would land: a pane of glass in the ring's colour. And the place that a
    /// carried tile left: a dark well.
    fn draw_edge_previews(
        &mut self,
        desktop: &Desktop,
        glass: &BTreeMap<String, LayerEffects>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let mut previews = std::mem::take(&mut self.edge.previews);
        let palette = self.palette();
        let brush = self.brush(glass);
        let radius = self.config.corner_radius;
        let fade = self.panel_fade();
        let key = |p: &Preview| (p.space, p.kind);
        for preview in &desktop.previews {
            let at = previews
                .iter()
                .position(|(k, _)| *k == key(preview))
                .unwrap_or_else(|| {
                    previews.push((key(preview), Panel::default()));
                    previews.len() - 1
                });
            let panel = &mut previews[at].1;
            let rect = preview.rect;
            let parent = self.space_parent(preview.space, scene);
            if preview.kind == PreviewKind::Well {
                // Below the windows: what floats above the tile floats above its place.
                let group = panel.show(scene, parent, rect, Z_WELL, fade, now_ms);
                let clip = (radius > 0.0).then(|| self.config.window_corner(radius));
                let dark = fill(BLACK, WELL, brush.tone.glass_seen);
                let [floor, edge, ..] = &mut panel.solids;
                Draw::solid(dark, rect, 0)
                    .clip(clip)
                    .put(scene, group, floor, true, None);
                Draw::line(paint(brush.tone.hairline), rect, 1)
                    .clip(clip)
                    .put(scene, group, edge, true, None);
                continue;
            }
            // Below what is carried, above everything it is carried over.
            let top = self.top_of(desktop, preview.space);
            // In a picture of the overview that is in a space of its own, above all pictures.
            let picture = preview.space.and_then(|s| desktop.space(s));
            let picture = picture.filter(|s| s.picture.is_some());
            let z = if picture.is_some() { top + 3 } else { top - 1 };
            // As wide on the screen as anywhere.
            let line = 2.0 / picture.map_or(1.0, |s| s.view.scale.max(0.1));
            // To another target it glides, quickly.
            let shown = panel.group.is_some_and(|g| scene.get(g).is_some());
            let glides = shown && preview.kind != PreviewKind::Snap;
            let spring = self.preview_spring().filter(|_| glides);
            let group = panel.show(scene, parent, rect, z, fade, now_ms);
            let title = preview.kind == PreviewKind::DropTitle;
            let radius = if title {
                PILL_RADIUS.min(rect.h * 0.5)
            } else {
                brush.pane(scene, group, &mut panel.pane, rect, radius, 0, true, spring);
                radius
            };
            let tint = fill(palette.ring.to_srgba(), 0.24, brush.tone.glass_seen);
            let [floor, edge, ..] = &mut panel.solids;
            Draw::solid(tint, rect, 1)
                .round(radius)
                .put(scene, group, floor, true, spring);
            Draw::outline(palette.ring, line, rect, 2)
                .round(radius)
                .put(scene, group, edge, true, spring);
        }
        previews.retain_mut(|(k, panel)| {
            desktop.previews.iter().any(|p| key(p) == *k) || !panel.hide(scene, fade, now_ms)
        });
        self.edge.previews = previews;
    }

    /// The ring around a selected container, and its colour in the gaps between the windows.
    fn draw_edge_selection(
        &mut self,
        desktop: &Desktop,
        selection: Option<Selection>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let mut panel = std::mem::take(&mut self.edge.selection);
        let fade = self.panel_fade();
        let lines = self.config.edge.settings.lines;
        let wanted = selection.filter(|s| self.space_visible(desktop, s.space, scene));
        if let Some(selection) = wanted {
            let palette = self.palette();
            let ring = selection.rect.expand(2.0);
            let radius = if self.config.corner_radius > 0.0 {
                self.config.corner_radius + 2.0
            } else {
                0.0
            };
            // Below its own windows, above what is below those.
            let z = desktop
                .items
                .iter()
                .zip(&self.heights)
                .filter(
                    |(i, _)| matches!(i, Item::Window(p) if p.in_focus && desktop.is_visible(i)),
                )
                .map(|(_, z)| *z)
                .min()
                .unwrap_or(10)
                - 1;
            let parent = self.space_parent(selection.space, scene);
            let group = panel.show(scene, parent, ring, z, fade, now_ms);
            Draw::solid(palette.gaps, ring, 0).round(radius).put(
                scene,
                group,
                &mut panel.solids[0],
                true,
                None,
            );
            Draw::line(palette.ring_line, ring.expand(1.0), 1)
                .round(if radius > 0.0 { radius + 1.0 } else { 0.0 })
                .put(scene, group, &mut panel.solids[1], lines, None);
            Draw::outline(palette.ring, 2.0, ring, 2).round(radius).put(
                scene,
                group,
                &mut panel.solids[2],
                true,
                None,
            );
        } else {
            panel.hide(scene, fade, now_ms);
        }
        self.edge.selection = panel;
    }

    /// The edges that are held, and the size beside them.
    fn draw_edge_resize(
        &mut self,
        desktop: &Desktop,
        glass: &BTreeMap<String, LayerEffects>,
        bounds: impl Fn(Rect) -> Rect,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        // What a key did before the look first drew is no news.
        let seen = self.edge.resize_seen;
        let serial = desktop.resize.map_or(seen.unwrap_or(0), |r| r.serial);
        if seen.is_some_and(|seen| seen != serial) {
            self.edge.resize_until = Some(now_ms + RESIZE_TAG_MS);
        }
        self.edge.resize_seen = Some(serial);
        self.edge.resize_until = self.edge.resize_until.filter(|&until| now_ms < until);

        let mut panel = std::mem::take(&mut self.edge.resize);
        let fade = self.panel_fade();
        let shown = desktop.resize.filter(|r| {
            (r.held || self.edge.resize_until.is_some())
                && self.space_visible(desktop, r.space, scene)
        });
        if let Some(resize) = shown {
            let palette = self.palette();
            let brush = self.brush(glass);
            let rect = resize.rect;
            let parent = self.space_parent(resize.space, scene);
            let z = self.top_of(desktop, resize.space) + 4;
            let fresh = panel.group.is_none();
            let group = panel.show(scene, parent, rect, z, fade, now_ms);
            // The pointer has the edge at once; after a key it moves with the window.
            let spring = match self.spring_for(Motion::SettleFast) {
                Transition::Spring(spring) if !resize.held && !fresh => Some(spring),
                _ => None,
            };
            let lines = self.config.edge.settings.lines;
            let [upright, level] = seams(&resize);
            for (index, seam) in [(0, upright), (2, level)] {
                let [line, solid] = [index, index + 1];
                let Some(seam) = seam else {
                    remove_aux_node(scene, &mut panel.solids[line]);
                    remove_aux_node(scene, &mut panel.solids[solid]);
                    continue;
                };
                Draw::line(palette.ring_line, seam.expand(1.0), 0)
                    .round(4.0)
                    .put(scene, group, &mut panel.solids[line], lines, spring);
                Draw::solid(palette.ring, seam, 1).round(3.0).put(
                    scene,
                    group,
                    &mut panel.solids[solid],
                    true,
                    spring,
                );
            }
            let size = format!("{:.0} × {:.0}", rect.w, rect.h);
            let share = resize
                .share
                .map_or_else(String::new, |s| format!("{:.0} %", s * 100.0));
            let style = self.style(StyledPart::ResizeTag);
            let width = brush.tag_width(&style, false, &size, &share);
            let tag = tag_place(&resize, [upright, level], width, bounds(rect));
            brush.tag(
                scene,
                group,
                &mut panel.tag,
                &style,
                tag,
                (None, &size, &share),
                2,
                true,
                spring,
            );
        } else {
            panel.hide(scene, fade, now_ms);
        }
        self.edge.resize = panel;
    }

    /// The edges between tiles that the pointer is on: a quiet capsule where the pointer is. Held,
    /// it has the accent colour, a line shows all of the edge, and a tag what each side gets.
    fn draw_edge_seams(
        &mut self,
        desktop: &Desktop,
        glass: &BTreeMap<String, LayerEffects>,
        bounds: impl Fn(Rect) -> Rect,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let mut panel = std::mem::take(&mut self.edge.seams);
        let fade = self.panel_fade();
        let on = desktop
            .seams
            .filter(|s| self.space_visible(desktop, Some(s.space), scene));
        let rests = on.filter(|s| {
            let since = *self.edge.seams_since.get_or_insert(now_ms);
            s.held || panel.group.is_some() || now_ms.saturating_sub(since) >= REST_MS
        });
        if on.is_none() || rests.is_some() {
            self.edge.seams_since = None;
        }
        let Some(seams) = rests else {
            panel.hide(scene, fade, now_ms);
            self.edge.seams = panel;
            return;
        };
        let palette = self.palette();
        let brush = self.brush(glass);
        let parent = self.space_parent(Some(seams.space), scene);
        let z = self.top_of(desktop, Some(seams.space)) + 4;
        let capsules = seam_capsules(&seams);
        let around = capsules.into_iter().flatten().next().unwrap_or(Rect::ZERO);
        let group = panel.show(scene, parent, around, z, fade, now_ms);
        let color = if seams.held {
            palette.ring
        } else {
            brush.tone.ink.to_linear()
        };
        let marks = [(seams.upright, true), (seams.level, false)];
        for (index, ((mark, upright), capsule)) in marks.into_iter().zip(capsules).enumerate() {
            let slots = &mut panel.solids[index * 3..index * 3 + 3];
            let (Some(mark), Some(capsule)) = (mark, capsule) else {
                slots.iter_mut().for_each(|s| remove_aux_node(scene, s));
                continue;
            };
            let whole = seam_line(&mark, upright);
            Draw::solid(palette.ring, whole, 0)
                .round(1.0)
                .opacity(0.5)
                .put(scene, group, &mut slots[0], seams.held, None);
            Draw::line(outside_line(color), capsule.expand(1.0), 1)
                .round(4.0)
                .put(scene, group, &mut slots[1], true, None);
            Draw::solid(color, capsule, 2)
                .round(3.0)
                .put(scene, group, &mut slots[2], true, None);
        }
        let shares = |mark: Option<SeamMark>| {
            mark.map(|m| {
                let [a, b] = m.shares.map(|s| s * 100.0);
                format!("{a:.0} % | {b:.0} %")
            })
        };
        let (first, more) = match (shares(seams.upright), shares(seams.level)) {
            (Some(across), Some(down)) => (across, down),
            (one, other) => (one.or(other).unwrap_or_default(), String::new()),
        };
        let style = self.style(StyledPart::ShareTag);
        let width = brush.tag_width(&style, false, &first, &more);
        let place = seam_tag_place(&seams, width, bounds(around));
        if seams.held {
            brush.tag(
                scene,
                group,
                &mut panel.tag,
                &style,
                place,
                (None, &first, &more),
                3,
                true,
                None,
            );
        } else {
            remove_tag(scene, &mut panel.tag);
        }
        self.edge.seams = panel;
    }
}

/// The capsules on the upright edge and on the level one: at the pointer, in the gap and one pixel
/// on both sides of it. Where two meet they are shorter, so that they look like a corner.
pub(super) fn seam_capsules(seams: &Seams) -> [Option<Rect>; 2] {
    let both = seams.upright.is_some() && seams.level.is_some();
    let long: f32 = if both { 56.0 } else { 96.0 };
    let along = |at: f32, from: f32, length: f32| {
        let long = long.min(length);
        let start = (at - long * 0.5).min(from + length - long).max(from);
        (start, long)
    };
    let upright = seams.upright.map(|mark| {
        let r = mark.rect;
        let thick = (r.w + 2.0).max(6.0);
        let (y, h) = along(seams.at.y, r.y, r.h);
        Rect::new(r.center().x - thick * 0.5, y, thick, h)
    });
    let level = seams.level.map(|mark| {
        let r = mark.rect;
        let thick = (r.h + 2.0).max(6.0);
        let (x, w) = along(seams.at.x, r.x, r.w);
        Rect::new(x, r.center().y - thick * 0.5, w, thick)
    });
    [upright, level]
}

/// The thin line on all of an edge.
fn seam_line(mark: &SeamMark, upright: bool) -> Rect {
    let (r, c) = (mark.rect, mark.rect.center());
    if upright {
        Rect::new(c.x - 1.0, r.y + 10.0, 2.0, (r.h - 20.0).max(0.0))
    } else {
        Rect::new(r.x + 10.0, c.y - 1.0, (r.w - 20.0).max(0.0), 2.0)
    }
}

/// Where the tag with the shares goes: beside the pointer, off the edges, inside `bounds`.
pub(super) fn seam_tag_place(seams: &Seams, width: f32, bounds: Rect) -> Rect {
    const H: f32 = 28.0;
    const AWAY: f32 = 17.0;
    let Point { x, y } = seams.at;
    let right = seams.upright.map(|m| m.rect);
    let below = seams.level.map(|m| m.rect);
    let x = right.map_or(x - width * 0.5, |r| {
        let after = r.right() + AWAY;
        if after + width <= bounds.right() - 4.0 {
            after
        } else {
            r.x - AWAY - width
        }
    });
    let y = below.map_or(y - H * 0.5, |r| {
        let after = r.bottom() + AWAY;
        if after + H <= bounds.bottom() - 4.0 {
            after
        } else {
            r.y - AWAY - H
        }
    });
    let inside = |v: f32, from: f32, to: f32| v.min(to).max(from);
    Rect::new(
        inside(x, bounds.x + 4.0, bounds.right() - width - 4.0).round(),
        inside(y, bounds.y + 4.0, bounds.bottom() - H - 4.0).round(),
        width,
        H,
    )
}

/// Where the tag with the size goes: beside the held edge, on the side with room in `bounds`.
pub(super) fn tag_place(
    r: &Resize,
    [upright, level]: [Option<Rect>; 2],
    width: f32,
    bounds: Rect,
) -> Rect {
    const H: f32 = 28.0;
    const AWAY: f32 = 17.0;
    let center = r.rect.center();
    let (x, y) = if let Some(seam) = upright {
        let right = seam.right() + AWAY;
        let x = if right + width <= bounds.right() - 4.0 {
            right
        } else {
            seam.x - AWAY - width
        };
        (x, center.y - H * 0.5)
    } else if let Some(seam) = level {
        let below = seam.bottom() + AWAY;
        let y = if below + H <= bounds.bottom() - 4.0 {
            below
        } else {
            seam.y - AWAY - H
        };
        (center.x - width * 0.5, y)
    } else {
        (center.x - width * 0.5, center.y - H * 0.5)
    };
    Rect::new(x.round(), y.round(), width, H)
}

/// The marks on the edges that a resize moves: on an upright edge, and on a level one. Each is 96
/// long, less on a short edge, and as wide as the gap and one pixel on both sides of it.
pub(super) fn seams(r: &Resize) -> [Option<Rect>; 2] {
    let thick = (r.gap + 2.0).max(6.0);
    let center = r.rect.center();
    let half = r.gap * 0.5;
    let x = if r.edges.right {
        Some(r.rect.right() + half)
    } else {
        r.edges.left.then_some(r.rect.x - half)
    };
    let y = if r.edges.bottom {
        Some(r.rect.bottom() + half)
    } else {
        r.edges.top.then_some(r.rect.y - half)
    };
    let (tall, wide) = (r.rect.h.min(96.0), r.rect.w.min(96.0));
    [
        x.map(|x| Rect::new(x - thick * 0.5, center.y - tall * 0.5, thick, tall)),
        y.map(|y| Rect::new(center.x - wide * 0.5, y - thick * 0.5, wide, thick)),
    ]
}

/// What lies over a window to dim it by `strength`. The renderer mixes it in linear light, where a
/// number darkens much less than the same number does in sRGB, where SwayFX mixes. This one comes out
/// as in sRGB: exactly on black and white content, close to it between them.
pub(super) fn dimming(color: Srgba, strength: f32) -> LinearRgba {
    let part = (color.a * strength).clamp(0.0, 1.0);
    let light = |of: f32| Srgba::new(of, of, of, 1.0).to_linear().r;
    let a = 1.0 - light(1.0 - part);
    let channel = |of: f32| light(of * part) / a.max(f32::EPSILON);
    LinearRgba {
        r: channel(color.r),
        g: channel(color.g),
        b: channel(color.b),
        a,
    }
}
