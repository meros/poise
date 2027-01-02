//! The bar over a tabbed or stacked group, with a pill for each window.

use std::collections::BTreeMap;

use poise_desktop::{Desktop, Group, Item, ItemKey, slot_tag};
use poise_math::{LinearRgba, Rect};
use poise_scene::{HitTag, SceneGraph, SceneNodeId, SceneNodeKind, Transition, part_line};
use poise_types::{
    LayerEffects, PartStyle, StyledPart, TabStyle, TitleAlign, TitleBars, TitleClass,
};

use super::brush::{Brush, Draw, Pane};
use super::fade::Fade;
use super::palette::fill;
use super::{STATE_MS, STRIP_GAP, STRIP_INSET, badge_dot};
use crate::SceneReconciler;
use crate::reconciler::{remove_aux_node, shifted};

/// Room beside the title in a pill.
pub(super) const PILL_PAD: f32 = 12.0;

const PILL_GAP: f32 = 2.0;

/// One tab as drawn.
#[derive(Debug, Clone)]
pub(super) struct Pill {
    item: ItemKey,
    /// How much of the look's own fill shows.
    pub(super) fill: Fade<f32>,
    /// How much shows of the fill that `poise_style title.current` sets.
    styled: Fade<f32>,
    /// How far that is the one of `title.focused`.
    focus: Fade<f32>,
    slot: Option<SceneNodeId>,
    /// The frame of a solid one.
    edge: Option<SceneNodeId>,
    dot: Option<SceneNodeId>,
    text: Option<SceneNodeId>,
}

impl Pill {
    /// Whether its colours are where they go.
    pub(super) fn done(&self) -> bool {
        self.fill.done() && self.styled.done() && self.focus.done()
    }

    fn nodes(&self) -> impl Iterator<Item = SceneNodeId> + use<> {
        [self.slot, self.edge, self.dot, self.text]
            .into_iter()
            .flatten()
    }
}

/// The titles of one group as drawn.
#[derive(Debug, Clone, Default)]
pub(super) struct Strip {
    pane: Pane,
    pub(super) pills: Vec<Pill>,
    /// Where it is, or goes.
    pub(super) bar: Rect,
    seen: bool,
}

impl Strip {
    pub(super) fn nodes(&self) -> Vec<SceneNodeId> {
        [self.pane.glass, self.pane.rim]
            .into_iter()
            .flatten()
            .chain(self.pills.iter().flat_map(Pill::nodes))
            .collect()
    }
}

/// One colour with `top` over `below`.
fn over(top: LinearRgba, below: LinearRgba) -> LinearRgba {
    if top.a <= 0.0 {
        return below;
    }
    let through = below.a * (1.0 - top.a);
    let a = top.a + through;
    if through <= 0.0 {
        return top;
    }
    let mix = |t: f32, b: f32| (t * top.a + b * through) / a;
    LinearRgba::new(
        mix(top.r, below.r),
        mix(top.g, below.g),
        mix(top.b, below.b),
        a,
    )
}

/// Where the bar of `g` is.
pub(crate) fn bar_of(g: &Group) -> Rect {
    let h = (g.body.y - g.outer.y - STRIP_GAP).max(1.0);
    Rect::new(g.outer.x, g.outer.y, g.outer.w, h)
}

impl SceneReconciler {
    /// The titles of each group that shows them: a capsule of glass, and a pill for each tab.
    pub(crate) fn draw_edge_strips(
        &mut self,
        desktop: &Desktop,
        glass: &BTreeMap<String, LayerEffects>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        self.step_strip_flights(desktop, scene);
        let mut strips = std::mem::take(&mut self.edge.strips);
        for strip in strips.values_mut() {
            strip.seen = false;
        }
        let brush = self.brush(glass);
        let tone = brush.tone;
        // The fills fade by themselves.
        let ahead = self.palette_ahead().tone;
        let align = self.config.edge.title_align;
        let [current, focused] =
            [false, true].map(|focused| self.style(StyledPart::CurrentTitle { focused }));
        let solid = (self.config.edge.settings.tabs == TabStyle::Solid)
            .then(|| self.config.titles.unwrap_or_default());
        let ring_ms = self.config.ring_ms();
        let turns = self.config.animate_layout && ring_ms > 0.0;
        let title = &brush.title;
        let pad = title.padding;
        for (index, item) in desktop.items.iter().enumerate() {
            let Item::Group(g) = item else { continue };
            let shows = self.group_shows(g);
            if g.slots.is_empty() || shows <= 0.0 || !self.space_visible(desktop, g.space, scene) {
                continue;
            }
            let flight = self.journeys.strip(g.id);
            let travels = self.passages.travels(g.space);
            let waits = flight.is_some_and(|f| f.waits)
                || travels && g.space.is_some_and(|s| self.passages.waits(s));
            if waits && let Some(strip) = strips.get_mut(&g.id) {
                // It goes with its windows, and they wait.
                strip.seen = true;
                continue;
            }
            let parent = flight.map_or_else(|| self.space_parent(g.space, scene), |f| f.node);
            let z = self.heights[index];
            let fresh = !strips.contains_key(&g.id);
            let strip = strips.entry(g.id).or_default();
            strip.seen = true;
            // It goes together with its windows, so it waits when they do.
            let mut windows = g.slots.iter().filter_map(|slot| slot.window);
            if fresh || !windows.any(|w| self.settle.is_held(w)) {
                strip.bar = shifted(bar_of(g), self.still_to_go(g.space));
            }
            let bar = strip.bar;
            let spring = match self.spring_for(g.motion) {
                Transition::Spring(spring) if !fresh => Some(spring),
                _ => None,
            };
            for id in strip.nodes() {
                if scene.get(id).is_some_and(|n| n.parent != Some(parent)) {
                    scene.reparent(id, parent);
                }
            }
            let solid = solid.as_ref();
            if let Some(titles) = solid {
                let colors = &titles.unfocused;
                Draw::solid(colors.background.to_linear(), bar, z)
                    .round(title.radius)
                    .put(scene, parent, &mut strip.pane.glass, true, spring);
                Draw::line((colors.border.to_linear(), 1.0), bar, z)
                    .round(title.radius)
                    .put(scene, parent, &mut strip.pane.rim, true, spring);
            } else {
                brush.pane(
                    scene,
                    parent,
                    &mut strip.pane,
                    bar,
                    title.radius,
                    z,
                    true,
                    spring,
                );
            }

            // Pills of tabs that went are removed; the others keep their nodes and their fade.
            let mut old = std::mem::take(&mut strip.pills);
            let count = g.slots.len() as f32;
            let stacked = g.kind == poise_desktop::GroupKind::Stack;
            let room = Rect::new(
                bar.x + STRIP_INSET,
                bar.y + STRIP_INSET,
                (bar.w - 2.0 * STRIP_INSET).max(1.0),
                (bar.h - 2.0 * STRIP_INSET).max(1.0),
            );
            for (at, slot) in g.slots.iter().enumerate() {
                let i = at as f32;
                let rect = if stacked {
                    let h = ((room.h - PILL_GAP * (count - 1.0)) / count).max(1.0);
                    Rect::new(room.x, room.y + i * (h + PILL_GAP), room.w, h)
                } else {
                    let w = ((room.w - PILL_GAP * (count - 1.0)) / count).max(1.0);
                    Rect::new(room.x + i * (w + PILL_GAP), room.y, w, room.h)
                };
                let hovered = self.hovered_tab() == Some((g.id, slot.item));
                let style = if slot.focused { &focused } else { &current };
                // What is urgent says so in a colour of its own.
                let styled = slot.active && !slot.urgent && style.tinted;
                let shows = if styled {
                    0.0
                } else if slot.active {
                    ahead.active
                } else if hovered {
                    ahead.hover
                } else {
                    0.0
                };
                let [styled, focus] = [styled, slot.focused].map(|on| if on { 1.0 } else { 0.0 });
                let known = old.iter().position(|p| p.item == slot.item);
                let mut pill = known.map_or_else(
                    || Pill {
                        item: slot.item,
                        fill: Fade::at(shows, STATE_MS),
                        styled: Fade::at(styled, STATE_MS),
                        focus: Fade::at(focus, STATE_MS),
                        slot: None,
                        edge: None,
                        dot: None,
                        text: None,
                    },
                    |known| old.swap_remove(known),
                );
                let spring = spring.filter(|_| known.is_some());
                let [filled, styled, focus] = [
                    (&mut pill.fill, shows),
                    (&mut pill.styled, styled),
                    (&mut pill.focus, focus),
                ]
                .map(|(fade, to)| {
                    fade.head_in(to, ring_ms, turns, now_ms);
                    fade.draw(now_ms)
                });

                let (child, is_leaf) = match slot.item {
                    ItemKey::Window(w) => (w.raw(), true),
                    ItemKey::Group(g) => (g.raw(), false),
                };
                let colors = solid.map(|titles: &TitleBars| {
                    titles.colors(if slot.urgent {
                        TitleClass::Urgent
                    } else if slot.focused {
                        TitleClass::Focused
                    } else if slot.active {
                        TitleClass::FocusedInactive
                    } else {
                        TitleClass::Unfocused
                    })
                });
                let kind = SceneNodeKind::TabSlot {
                    container: g.id.raw(),
                    child,
                    window: slot.window,
                    is_leaf,
                    active: slot.active,
                    focused: slot.focused,
                    color: match colors {
                        Some(c) if slot.active || slot.urgent => c.background.to_linear(),
                        Some(c) => fill(c.text, filled, c.background),
                        None => {
                            let own = fill(tone.ink, filled, tone.glass_seen);
                            let paint = PartStyle::mix(&current, &focused, focus).fill;
                            over(fill(paint, paint.a * styled, tone.glass_seen), own)
                        }
                    },
                };
                let radius = if slot.active {
                    style.radius
                } else {
                    title.inner_radius(STRIP_INSET)
                };
                let radius = radius.min(rect.h * 0.5).min(rect.w * 0.5);
                let id = Draw::new(kind, rect, z + 1).round(radius).put(
                    scene,
                    parent,
                    &mut pill.slot,
                    true,
                    spring,
                );
                if let Some(c) = colors.filter(|_| slot.active || slot.urgent) {
                    Draw::line((c.border.to_linear(), 1.0), rect, z + 2)
                        .round(radius)
                        .put(scene, parent, &mut pill.edge, true, spring);
                } else if colors.is_none() && slot.active && !slot.urgent && style.line_width > 0.0
                {
                    Draw::part(part_line(style, rect), rect, z + 2).put(
                        scene,
                        parent,
                        &mut pill.edge,
                        true,
                        spring,
                    );
                } else {
                    remove_aux_node(scene, &mut pill.edge);
                }
                let tag = HitTag::Shell(slot_tag(g.id, slot.item));
                if scene.get(id).is_some_and(|n| n.hit != tag)
                    && let Some(n) = scene.get_mut(id)
                {
                    n.hit = tag;
                }

                let badge = slot.style.badge.as_ref();
                let dot = if slot.urgent {
                    Some(colors.map_or(tone.danger_dot, |c| c.text).to_linear())
                } else {
                    badge.map(|b| badge_dot(b, &tone))
                };
                let words = if slot.active { style } else { title };
                let (strong, ink) = if slot.urgent {
                    (true, tone.danger)
                } else if slot.focused {
                    (true, focused.text)
                } else if slot.active {
                    (false, current.text)
                } else {
                    (false, tone.ink_soft)
                };
                let ink = colors.map_or(ink, |c| c.text);
                let font = if strong {
                    words.strong_font()
                } else {
                    words.plain_font()
                };
                let size = words.font_size;
                let dot_w = if dot.is_some() { 14.0 } else { 0.0 };
                let pad = pad.min(rect.w * 0.25);
                let text_w = brush.text_width(&slot.label, &font, size) + 1.0;
                let free = (rect.w - 2.0 * pad - dot_w - text_w).max(0.0);
                let before = match align.unwrap_or(TitleAlign::Center) {
                    TitleAlign::Left => 0.0,
                    TitleAlign::Center => (free * 0.5).floor(),
                    TitleAlign::Right => free,
                };
                let x = rect.x + pad + before;
                if let Some(color) = dot {
                    let at = Rect::new(x, rect.y + (rect.h - 7.0) * 0.5, 7.0, 7.0);
                    Draw::solid(color, at, z + 3).round(3.5).put(
                        scene,
                        parent,
                        &mut pill.dot,
                        true,
                        spring,
                    );
                } else {
                    remove_aux_node(scene, &mut pill.dot);
                }
                let label = Rect::new(
                    x + dot_w,
                    rect.y,
                    (rect.right() - pad - x - dot_w).max(0.0),
                    rect.h,
                );
                Brush::label(&slot.label, ink.to_linear(), (&font, size), label, z + 3)
                    .naming(slot.names)
                    .put(scene, parent, &mut pill.text, label.w >= 8.0, spring);
                strip.pills.push(pill);
            }
            for pill in &old {
                for id in pill.nodes() {
                    scene.remove_node(id);
                }
            }
            if shows < 1.0 {
                for id in strip.nodes() {
                    if let Some(n) = scene.get_mut(id) {
                        n.opacity *= shows;
                    }
                }
            }
        }
        strips.retain(|_, strip| {
            if !strip.seen {
                for id in strip.nodes() {
                    scene.remove_node(id);
                }
            }
            strip.seen
        });
        self.edge.strips = strips;
    }
}
