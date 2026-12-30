//! The look "Edge, lift, glass" (`poise_look edge`, `docs/LOOK_EDGE.md`): a ring on the edge says
//! which window has the focus, a shadow says what is loose, and glass is what is not a window.
//!
//! Where windows go, the springs, the cross-fades and the settle rule are the
//! [`SceneReconciler`](crate::SceneReconciler)'s. This module draws what is on and around the
//! windows.
//!
//! A line that lets something through carries its strength as the opacity of its node and not in
//! its colour: the renderer blends an outline's opacity as clients and the mockup do, in sRGB,
//! and a colour's alpha in linear light.

mod bar;
mod brush;
mod fade;
mod palette;
mod panels;
mod strips;
mod styles;

use std::collections::BTreeMap;

use poise_desktop::{
    Badge, Desktop, FrameKind, GroupId, Item, Motion, Part, Placement, PreviewKind, SpaceId,
};
use poise_math::{LinearRgba, Point, Rect, Srgba};
use poise_scene::{
    Corner, HeavySides, Hold, NodeView, SceneGraph, SceneNodeId, SceneNodeKind, TextFont,
    Transition,
};
use poise_shell::Edges;
use poise_types::{
    EdgeSettings, LayerEffects, PartStyle, ShadowsUnder, StyledPart, TitleAlign, WindowDim,
    WindowId, WindowShadow,
};

use crate::SceneReconciler;
use crate::opening::Opening;
use crate::reconciler::{ReconcilerConfig, remove_aux_node, shadow_part};
use bar::Bar;
use brush::{Brush, How, Pane, TagNodes, remove_pane, remove_tag, wider};
use fade::{Fade, lerp};
use palette::{Paint, Palette, Ring, Tone, hex, outside_line};
use panels::{Panel, dimming};
use strips::Strip;
pub(crate) use strips::bar_of;
use styles::Styles;

pub(crate) use brush::{Draw, Place};
pub(crate) use fade::{arriving, leaving, left_after};

/// Height of the tab strip, unless the config sets `titlebar_padding`.
const STRIP_H: f32 = 32.0;
/// Between the strip and the window below it.
const STRIP_GAP: f32 = 2.0;
/// Between the strip's edge and the pills, and between two pills.
const STRIP_INSET: f32 = 4.0;
const PILL_RADIUS: f32 = 12.0;
/// Size of text on glass, when no font is configured.
const TEXT_PX: f32 = 13.0;

/// A change of state, such as a colour (Posture's `STATE`).
pub(crate) const STATE_MS: f32 = 150.0;
/// Another palette, as when the desktop turns light or dark (Posture's `PAGE`, over which its
/// panels and their glass fade: both start when the same switch is made).
const PALETTE_MS: f32 = 500.0;
/// A window that is picked up or put down (Posture's `MOVE`).
const LIFT_MS: f32 = 300.0;
/// One breath of an urgent ring, and how many there are.
const BREATH_MS: u64 = 1100;
const BREATHS: u64 = 2;
/// The start of a breath that is over: urgent, and steady.
const BREATHED: u64 = u64::MAX;

/// The opacity of a ring that remembers where the focus was.
const QUIET: f32 = 0.78;

/// What the config says about this look and that the reconciler has no setting for.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EdgeStyle {
    /// `titlebar_padding` is set: the strip is as high as sway's title bars.
    pub title_padding: bool,
    /// `title_align`, when it is set; titles are in the middle otherwise.
    pub title_align: Option<TitleAlign>,
    /// `shadows disable` is not set.
    pub shadows: bool,
    /// The shadow of every loose window, when the config describes one.
    pub shadow: Option<WindowShadow>,
    /// `poise_edge`.
    pub settings: EdgeSettings,
    /// What lies over windows without the focus.
    pub dim: WindowDim,
}

const BLACK: Srgba = hex(0x00_0000);

/// Height of one row of titles with the room below it.
pub(crate) fn row_height(config: &ReconcilerConfig) -> f32 {
    bar_height(config) + STRIP_GAP
}

/// Height of a tab strip, and of the title bar of a floating window.
pub(crate) fn bar_height(config: &ReconcilerConfig) -> f32 {
    let font = config.text_measure.as_ref().map_or(0.0, |m| {
        if config.parts.is_empty() {
            return m.line_height(&TextFont::default(), text_px(config));
        }
        let title = Styles::of(None, StyledPart::Title, config);
        m.line_height(&title.strong_font(), title.font_size)
    });
    let strip = match &config.titles {
        Some(titles) if config.edge.title_padding => titles.bar_height(font),
        // As the default strip has it, at least 4 px above and below the text in its pill.
        _ => STRIP_H.max(font + 4.0 * STRIP_INSET),
    };
    strip.ceil()
}

fn text_px(config: &ReconcilerConfig) -> f32 {
    if config.font.is_some() {
        config.title_font_px()
    } else {
        TEXT_PX
    }
}

/// The two parts of a shadow for a window lifted `lift`: 0 flat, 1 floating, 2 carried. Each is
/// `(alpha, reach, down)`.
fn shadow_parts(lift: f32) -> [(f32, f32, f32); 2] {
    let up = lift.min(1.0);
    let more = (lift - 1.0).max(0.0);
    [
        (
            lerp(0.26, 0.42, more) * up,
            lerp(26.0, 60.0, more),
            lerp(8.0, 22.0, more),
        ),
        (
            lerp(0.22, 0.20, more) * up,
            lerp(3.0, 6.0, more),
            lerp(1.0, 2.0, more),
        ),
    ]
}

/// The shadow that lies under a window, and the one close to its edge.
fn shadows(style: &EdgeStyle, lift: f32, focused: bool) -> [WindowShadow; 2] {
    if let Some(own) = style.shadow {
        let mut color = own.color_for(focused);
        color.a *= lift.min(1.0);
        // The colour is chosen here: with `inactive_color` left in, a flat window without the
        // focus would get that one, at its full strength.
        let main = WindowShadow {
            color,
            inactive_color: None,
            ..own
        };
        let none = WindowShadow {
            color: Srgba::new(0.0, 0.0, 0.0, 0.0),
            ..main
        };
        return [main, none];
    }
    shadow_parts(lift).map(|(alpha, blur_radius, down)| WindowShadow {
        enabled: true,
        blur_radius,
        offset: [0.0, down],
        color: Srgba::new(0.0, 0.0, 0.0, alpha),
        inactive_color: None,
    })
}

/// How much of an urgent ring shows `since` it turned urgent: two breaths, then steady.
fn breath(since: u64, now_ms: u64) -> f32 {
    let t = now_ms.saturating_sub(since);
    if t >= BREATH_MS * BREATHS {
        return 1.0;
    }
    let phase = (t % BREATH_MS) as f32 / BREATH_MS as f32;
    1.0 - 0.75 * (0.5 - 0.5 * (phase * std::f32::consts::TAU).cos())
}

/// What the look draws on one window, all of it inside the window's group.
#[derive(Debug, Clone)]
struct EdgeWindow {
    ring: Fade<Ring>,
    /// The palette that the ring is from ([`EdgeState::palettes`]).
    palette: u32,
    lift: Fade<f32>,
    /// How much of [`WindowDim`] lies over it.
    dim: Fade<f32>,
    /// How much of the window shows: less of one that a search leaves out.
    shows: Fade<f32>,
    urgent_since: Option<u64>,
    /// Lifted only because it moves: look again when it arrives.
    moving: bool,
    line: Option<SceneNodeId>,
    hairline: Option<SceneNodeId>,
    rim: Option<SceneNodeId>,
    contact: Option<SceneNodeId>,
    dimmer: Option<SceneNodeId>,
    /// Where the next window opens, while that shows.
    opening: Option<Opening>,
    pin: Pane,
    pin_parts: [Option<SceneNodeId>; 4],
    tag: TagNodes,
    bar: Bar,
}

impl EdgeWindow {
    fn new(ring: Ring, palette: u32, lift: f32, dim: f32, shows: f32) -> Self {
        Self {
            ring: Fade::at(ring, STATE_MS),
            palette,
            lift: Fade::at(lift, LIFT_MS),
            dim: Fade::at(dim, STATE_MS),
            shows: Fade::at(shows, STATE_MS),
            urgent_since: None,
            moving: false,
            line: None,
            hairline: None,
            rim: None,
            contact: None,
            dimmer: None,
            opening: None,
            pin: Pane::default(),
            pin_parts: [None; 4],
            tag: TagNodes::default(),
            bar: Bar::default(),
        }
    }

    /// Whether the next pass draws it another way with nothing but the clock moved. A fade that
    /// is over in time counts until a pass has drawn its end.
    fn changes(&self) -> bool {
        self.moving
            || self.opening.as_ref().is_some_and(Opening::changes)
            || !self.ring.done()
            || !self.lift.done()
            || !self.dim.done()
            || self.bar.changes()
            || !self.shows.done()
            || self.urgent_since.is_some_and(|t| t != BREATHED)
    }
}

pub(crate) const GROUP: SceneNodeKind = SceneNodeKind::Group {
    offscreen_required: false,
};

/// What this look drew last, kept by the reconciler.
#[derive(Debug, Clone, Default)]
pub(crate) struct EdgeState {
    /// Boxed: each is taken out and put back in every frame that draws it.
    windows: BTreeMap<WindowId, Box<EdgeWindow>>,
    /// Those of them that [`EdgeWindow::changes`]: it is asked many times in a frame.
    changing: Vec<WindowId>,
    strips: BTreeMap<GroupId, Strip>,
    previews: Vec<((Option<SpaceId>, PreviewKind), Panel)>,
    selection: Panel,
    resize: Panel,
    seams: Panel,
    /// When the pointer came to an edge between tiles whose mark does not show yet.
    seams_since: Option<u64>,
    /// The last key resize seen, and until when its size shows.
    resize_seen: Option<u64>,
    resize_until: Option<u64>,
    /// The last serial seen of [`poise_desktop::OpensAt`].
    opening_seen: Option<u64>,
    /// The user chose where the next window opens since the last pass.
    opening_chosen: bool,
    /// Whether a ring tells anything: with more than one window on screen.
    several: bool,
    /// An overview is up: its mark says what is picked, and no window has a ring.
    choosing: bool,
    /// The colours, on their way to those of the config.
    palette: Option<Fade<Palette>>,
    /// The colours of this pass.
    drawn: Option<Palette>,
    /// The styles of what is beside the windows.
    styles: Option<Styles>,
    /// How many palettes there have been.
    palettes: u32,
    /// The palette fades in this pass, or ends in it: everything has to be drawn.
    recoloring: bool,
}

impl EdgeState {
    /// Whether something here still changes with time alone.
    pub(crate) fn running(&self) -> bool {
        self.resize_until.is_some()
            || self.seams_since.is_some()
            || self.palette.is_some_and(|p| !p.done())
            || self.styles.as_ref().is_some_and(Styles::fades)
            || !self.changing.is_empty()
            || self
                .strips
                .values()
                .any(|s| s.pills.iter().any(|p| !p.done()))
    }

    /// Whether a pass that only moves the clock has nothing to draw on `window`.
    pub(crate) fn at_rest(&self, window: WindowId) -> bool {
        !self.recoloring && !self.changing.contains(&window)
    }

    /// The nodes that are not in a window's group.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = SceneNodeId> + '_ {
        let panels = self.previews.iter().map(|(_, panel)| panel);
        panels
            .chain([&self.selection, &self.resize, &self.seams])
            .filter_map(|panel| panel.group)
            .chain(self.strips.values().flat_map(Strip::nodes))
    }

    /// The group nodes of the previews.
    #[cfg(test)]
    pub(crate) fn preview_groups(&self) -> impl Iterator<Item = SceneNodeId> + '_ {
        self.previews.iter().filter_map(|(_, panel)| panel.group)
    }

    /// The part of the frame of `window` that is `local` in `node`.
    pub(crate) fn part_at(
        &self,
        scene: &SceneGraph,
        window: WindowId,
        node: SceneNodeId,
        local: Point,
    ) -> Option<Part> {
        self.windows.get(&window)?.bar.part_at(scene, node, local)
    }

    /// The glass of the tag on `window`.
    pub(crate) fn tag_node(&self, window: WindowId) -> Option<SceneNodeId> {
        self.windows.get(&window)?.tag.pane.glass
    }

    /// What lies over `window` while it is dimmed.
    pub(crate) fn dim_node(&self, window: WindowId) -> Option<SceneNodeId> {
        self.windows.get(&window)?.dimmer
    }

    /// The lines around `window`, its second shadow and its title bar, as they are drawn.
    pub(crate) fn frame_nodes(&self, window: WindowId) -> impl Iterator<Item = SceneNodeId> {
        self.windows.get(&window).into_iter().flat_map(|w| {
            let lines = [w.contact, w.line, w.hairline, w.rim];
            lines.into_iter().flatten().chain(w.bar.nodes())
        })
    }

    /// Its nodes went with its group, or go with the group's closing animation.
    pub(crate) fn forget(&mut self, window: WindowId) {
        self.windows.remove(&window);
        self.changing.retain(|w| *w != window);
    }

    /// Read what concerns all windows, before they are drawn.
    pub(crate) fn begin(&mut self, desktop: &Desktop, config: &ReconcilerConfig, now_ms: u64) {
        let wanted = Palette::of(config);
        let palette = self
            .palette
            .get_or_insert_with(|| Fade::at(wanted, PALETTE_MS));
        if palette.to != wanted {
            palette.head(wanted, config.animate_layout, now_ms);
            self.palettes += 1;
        } else if !config.animate_layout {
            palette.head(wanted, false, now_ms);
        }
        let restyled = self.styles.as_ref().is_some_and(Styles::fades);
        Styles::begin(&mut self.styles, config, now_ms);
        let fades = self.styles.as_ref().is_some_and(Styles::fades);
        self.recoloring = !palette.done() || restyled || fades;
        self.drawn = Some(palette.draw(now_ms));
        let mut shown = 0;
        let mut chosen = self.opening_seen.unwrap_or(0);
        // The row of the switcher has nothing to choose but whole workspaces.
        let chooses = |o: &poise_desktop::Overview| o.new_place.is_some() && o.view.opacity > 0.5;
        self.choosing = desktop.overviews.iter().any(chooses);
        for item in &desktop.items {
            let Item::Window(p) = item else { continue };
            if let Some(opens) = p.opens_at {
                chosen = opens.serial;
            }
            if desktop.is_visible(item) {
                shown += 1;
            }
        }
        self.several = shown > 1;
        // What was chosen before the look first drew is no news.
        self.opening_chosen = self.opening_seen.is_some_and(|seen| seen != chosen);
        self.opening_seen = Some(chosen);
    }
}

/// The frame of one window this frame, for the nodes that the reconciler itself keeps.
#[derive(Debug, Clone)]
pub(crate) struct EdgeFrame {
    /// Where the next window opens: sides of the ring that are heavier.
    pub(crate) heavy: Option<Box<HeavySides>>,
    pub(crate) ring: LinearRgba,
    ring_line: Paint,
    pub(crate) ring_opacity: f32,
    pub(crate) shadow: WindowShadow,
    contact: WindowShadow,
    /// The colour over the window, and how much of it.
    dim: (Srgba, f32),
    /// How much of the window shows.
    pub(crate) shows: f32,
}

/// The dot of an agent's tag: its hue says what the agent does.
fn badge_dot(badge: &Badge, tone: &Tone) -> LinearRgba {
    if badge.asks {
        return tone.warn.to_linear();
    }
    poise_math::Oklch::new(tone.dot, 0.09, badge.hue, 1.0).to_linear_rgba()
}

/// What a tag says: its first letter large, as every word of the shell.
fn sentence(text: &str) -> String {
    let words = text.replace('_', " ");
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

impl SceneReconciler {
    pub(crate) fn ring_color(&self) -> LinearRgba {
        self.palette().ring
    }

    /// How `part` looks now.
    pub(crate) fn style(&self, part: StyledPart) -> PartStyle {
        Styles::of(self.edge.styles.as_ref(), part, &self.config)
    }

    pub(crate) fn label_width(&self, text: &str, font: &TextFont, size: f32) -> f32 {
        self.brush(&BTreeMap::new()).text_width(text, font, size)
    }

    pub(crate) fn words(text: &str, color: Srgba, font: &TextFont, size: f32, rect: Rect) -> Draw {
        let kind = SceneNodeKind::TextLabel {
            text: text.to_string(),
            color: color.to_linear(),
            font_size: size,
            font: font.clone(),
            names: None,
        };
        Draw::new(kind, rect, 2)
    }

    /// The colours to draw with now.
    fn palette(&self) -> Palette {
        self.edge.drawn.unwrap_or_else(|| Palette::of(&self.config))
    }

    /// The colours that [`Self::palette`] is on its way to.
    fn palette_ahead(&self) -> Palette {
        let palette = self.edge.palette;
        palette.map_or_else(|| Palette::of(&self.config), |p| p.to)
    }

    fn brush<'a>(&'a self, glass: &'a BTreeMap<String, LayerEffects>) -> Brush<'a> {
        Brush {
            glass,
            tone: self.palette().tone,
            title: self.style(StyledPart::Title),
            measure: self.config.text_measure.as_deref(),
        }
    }

    /// The ring that `p` should have. It fades by itself, so its colour is the one ahead.
    fn wanted_ring(&self, p: &Placement, desktop: &Desktop, border_w: f32) -> Ring {
        let palette = self.palette_ahead();
        let ring = |color: LinearRgba, opacity: f32| Ring {
            color: LinearRgba { a: 1.0, ..color },
            line: outside_line(color),
            opacity: opacity * color.a,
        };
        let style = &p.frame.style;
        let focused = p.in_focus && desktop.selection.is_none() && !self.edge.choosing;
        let tells = self.edge.several || self.config.edge.settings.lone_ring;
        if border_w <= 0.0 || p.frame.kind == FrameKind::Fullscreen {
            ring(palette.ring, 0.0)
        } else if p.urgent {
            ring(palette.urgent, 1.0)
        } else if style.badge.as_ref().is_some_and(|b| b.asks) {
            ring(palette.tone.warn.to_linear(), 1.0)
        } else if focused && tells {
            ring(palette.ring, 1.0)
        } else if p.resting_focus && tells && !self.edge.choosing {
            ring(palette.quiet, QUIET)
        } else {
            ring(palette.ring, 0.0)
        }
    }

    /// Work out ring and shadow of `p` for this frame. `moving`: it is on its way to its place.
    /// `seen`: it is drawn this frame. A window out of sight (its workspace switched away) has
    /// nothing to fade: its ring and shadow are at once where they head, and the loop makes no
    /// frames for a fade that nobody sees.
    pub(crate) fn edge_frame(
        &mut self,
        p: &Placement,
        desktop: &Desktop,
        border_w: f32,
        moving: bool,
        seen: bool,
        now_ms: u64,
    ) -> EdgeFrame {
        let style = self.config.edge;
        let animate = self.config.animate_layout && seen;
        let mut ring = self.wanted_ring(p, desktop, border_w);
        let floats = p.plan.states.tiled == Edges::NONE;
        let fullscreen = p.frame.kind == FrameKind::Fullscreen;
        // On the way that the user sent it, until it arrives: also when the layout changes meanwhile.
        let was_crossing = || self.edge.windows.get(&p.window).is_some_and(|w| w.moving);
        let crossing = moving && (p.passing || (p.lifted && was_crossing()));
        let allowed = style.shadows && p.frame.style.shadow != Some(false) && !fullscreen;
        // A window that the pointer resizes stays where it is.
        let resized =
            desktop.resize.is_some_and(|r| r.held) || desktop.seams.is_some_and(|s| s.held);
        let carried = p.scratchpad
            || p.carried.is_some()
            || crossing
            || (p.motion == Motion::Follow && !resized);
        let lift = if !allowed {
            0.0
        } else if carried {
            2.0
        } else if floats
            || p.frame.style.shadow == Some(true)
            || style.settings.shadows_under == ShadowsUnder::All
        {
            1.0
        } else {
            0.0
        };

        let palettes = self.edge.palettes;
        let chosen = self.edge.opening_chosen;
        let spring = (animate && self.config.moves()).then_some(self.config.spring);
        let ring_ms = self.config.ring_ms();
        let turns = animate && ring_ms > 0.0;
        let next_window = style.settings.next_window;
        let dim = if p.in_focus || fullscreen {
            0.0
        } else {
            p.frame.style.dim_inactive.unwrap_or(style.dim.amount)
        };
        let hovered = self.hovered_button();
        let hovered = hovered
            .filter(|(w, _)| *w == p.window)
            .map(|(_, part)| part);
        let shows = p.view.map_or(1.0, |v| v.opacity);
        // The new window is not drawn yet, and this one has not made room for it.
        let waits = self.settle.is_held(p.window);
        let w = self
            .edge
            .windows
            .entry(p.window)
            .or_insert_with(|| Box::new(EdgeWindow::new(ring, palettes, lift, dim, shows)));
        if border_w > 0.0
            && !fullscreen
            && let Some(opens) = p.opens_at
        {
            Opening::point(&mut w.opening, opens.side, chosen, next_window, now_ms);
        }
        if let Some(opening) = &mut w.opening {
            opening.step(p.opens_at.map(|o| o.side), waits, spring, now_ms);
            // Also a lone window has a ring for this, and one that waits keeps its own.
            if opening.shows() && ring.opacity == 0.0 && border_w > 0.0 && !fullscreen {
                ring.opacity = 1.0;
            }
        }
        w.opening.take_if(|o| o.is_over());
        match &self.edge.palette {
            // One that was hidden meanwhile is as far as the others are.
            Some(palette) if w.palette != palettes => {
                w.palette = palettes;
                w.ring.head_beside(ring, palette, animate, now_ms);
            }
            _ => w.ring.head_in(ring, ring_ms, turns, now_ms),
        }
        w.dim.head_in(dim, ring_ms, turns, now_ms);
        w.lift.head(lift, animate, now_ms);
        w.bar.hover(hovered, ring_ms, turns, now_ms);
        w.shows.head_in(shows, STATE_MS, animate, now_ms);
        w.moving = crossing;
        w.urgent_since = match w.urgent_since {
            _ if !p.urgent => None,
            // It breathes while out of sight too: it is still to be seen when it shows.
            _ if !self.config.animate_layout => Some(BREATHED),
            None => Some(now_ms),
            Some(t) if now_ms.saturating_sub(t) >= BREATH_MS * BREATHS => Some(BREATHED),
            since => since,
        };
        let ring = w.ring.draw(now_ms);
        let breath = w
            .urgent_since
            .filter(|t| *t != BREATHED)
            .map_or(1.0, |t| breath(t, now_ms));
        let [shadow, contact] = shadows(&style, w.lift.draw(now_ms), p.in_focus);
        let indicator = self.edge.drawn.map_or(ring.color, |p| p.indicator);
        let heavy = w.opening.as_ref().map(|o| o.heavy(indicator));
        let dim_color = if p.urgent {
            style.dim.urgent
        } else {
            style.dim.unfocused
        };
        let dim = w.dim.draw(now_ms);
        let shows = w.shows.draw(now_ms);
        EdgeFrame {
            heavy: heavy.map(Box::new),
            ring: ring.color,
            ring_line: ring.line,
            ring_opacity: ring.opacity * breath,
            shadow,
            contact,
            dim: (dim_color, dim),
            shows,
        }
    }

    /// Draw the title bar, the lines, the marks and the tags of `p` in its group.
    pub(crate) fn draw_edge_window(
        &mut self,
        scene: &mut SceneGraph,
        p: &Placement,
        frame: &EdgeFrame,
        at: &Place,
        glass: &BTreeMap<String, LayerEffects>,
        now_ms: u64,
    ) {
        let Some(mut w) = self.edge.windows.remove(&p.window) else {
            return;
        };
        let palette = self.palette();
        let tone = palette.tone;
        let framed = at.visible && at.parts > 0.001 && at.framed;
        let config = &self.config;
        let parts = at.parts * at.opacity;
        let lines = if config.edge.settings.lines {
            parts
        } else {
            0.0
        };
        let with = How::With;

        // The line outside the ring takes no room: it lies in the gap.
        let (color, strength) = frame.ring_line;
        Draw::line(
            (color, strength * frame.ring_opacity * lines),
            wider(1.0),
            0,
        )
        .corner(Corner::Ring(1.0))
        .put(scene, at.group, &mut w.line, framed, with(Hold::Ring));
        // The hairline lies under the ring, on the inside of the room that the ring has.
        let (color, strength) = palette.hairline;
        Draw::line((color, strength * lines), wider(1.0), 0)
            .corner(Corner::Inner(1.0))
            .put(
                scene,
                at.group,
                &mut w.hairline,
                framed && frame.ring_opacity < 0.999,
                with(Hold::Inside),
            );
        // Beside the ring it would be a second line.
        let (rim, strength) = palette.rim;
        let rim = (rim, strength * (1.0 - frame.ring_opacity) * lines);
        Draw::line(rim, wider(0.0), 2)
            .corner(Corner::Inner(0.0))
            .put(scene, at.group, &mut w.rim, framed, with(Hold::Inside));

        let contact = SceneNodeKind::WindowShadow {
            color: frame.contact.color,
            blur_radius: frame.contact.blur_radius,
            offset: frame.contact.offset,
        };
        let [left, top, right, bottom] = shadow_part(&frame.contact).by;
        let room = Rect::new(left, top, right - left, bottom - top);
        Draw::new(contact, room, -1)
            .opacity(at.opacity)
            .corner(Corner::Outer(0.0))
            .put(
                scene,
                at.group,
                &mut w.contact,
                at.visible && frame.contact.color.a > 0.001,
                with(Hold::Outer),
            );

        // Over the content, and nothing at all where nothing is dimmed.
        let (color, strength) = frame.dim;
        if strength > 0.001 {
            let over = dimming(color, strength);
            Draw::solid(LinearRgba { a: 1.0, ..over }, wider(0.0), 3)
                .opacity(over.a * at.opacity)
                .corner(Corner::Inner(0.0))
                .put(
                    scene,
                    at.group,
                    &mut w.dimmer,
                    at.visible,
                    with(Hold::Inside),
                );
        } else {
            remove_aux_node(scene, &mut w.dimmer);
        }

        let brush = self.brush(glass);
        self.draw_bar(scene, p, at, &brush, &mut w.bar, now_ms);
        if p.sticky && framed {
            let pin = Rect::new(-12.0, -8.0, 24.0, 16.0);
            let how = with(Hold::TopMiddle);
            brush.pane(scene, at.group, &mut w.pin, pin, 8.0, 4, true, how);
            let parts = pin_sign(pin.x + 7.0, pin.y + 3.0);
            for (rect, slot) in parts.into_iter().zip(&mut w.pin_parts) {
                Draw::solid(tone.ink.to_linear(), rect, 5)
                    .round(0.5)
                    .put(scene, at.group, slot, true, how);
            }
        } else {
            remove_pane(scene, &mut w.pin);
            for slot in &mut w.pin_parts {
                remove_aux_node(scene, slot);
            }
        }

        // What an agent does here, in the corner where text rarely is.
        let badge = p.frame.style.badge.as_ref().filter(|_| framed);
        let agent = self.style(StyledPart::AgentTag);
        let tag = badge.and_then(|badge| {
            let text = sentence(&badge.text);
            let width = brush.tag_width(&agent, true, &text, "");
            let fits = width + 28.0 <= at.content.w && at.content.h >= 70.0;
            fits.then_some((badge, text, width))
        });
        if let Some((badge, text, width)) = tag {
            let rect = Rect::new(-14.0 - width, -14.0 - 28.0, width, 28.0);
            let how = with(Hold::BottomRight);
            let tone = Tone {
                warn: agent.warning,
                ..tone
            };
            let words = (Some(badge_dot(badge, &tone)), text.as_str(), "");
            brush.tag(
                scene, at.group, &mut w.tag, &agent, rect, words, 4, true, how,
            );
        } else {
            remove_tag(scene, &mut w.tag);
        }
        let changes = w.changes();
        if changes != self.edge.changing.contains(&p.window) {
            if changes {
                self.edge.changing.push(p.window);
            } else {
                self.edge.changing.retain(|w| *w != p.window);
            }
        }
        self.edge.windows.insert(p.window, w);
    }

    /// Take the titles of `group` out of the picture they are drawn in, all under one node that is
    /// shown by a view, and give that and where they are laid out. `None`: none are drawn.
    pub(crate) fn lift_strip(
        &self,
        group: GroupId,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> Option<(SceneNodeId, Rect)> {
        let strip = self.edge.strips.get(&group)?;
        let (nodes, bar): (Vec<SceneNodeId>, _) = (strip.nodes(), strip.bar);
        let first = nodes.iter().find_map(|id| scene.get(*id))?;
        let (parent, rect) = (first.parent?, first.local_rect);
        let holder = scene.add_node(parent, GROUP, rect);
        let (rest, at) = (NodeView::REST, rect.center());
        scene.move_view(holder, rest, at, Transition::Jump, now_ms);
        for id in nodes {
            scene.reparent(id, holder);
        }
        scene.reparent_view(holder, scene.root);
        Some((holder, bar))
    }

    /// The node that what is in `space` hangs under.
    fn space_parent(&self, space: Option<SpaceId>, scene: &SceneGraph) -> SceneNodeId {
        space
            .and_then(|s| self.space_group(s))
            .unwrap_or(scene.root)
    }

    /// The height of the highest item of `space`.
    fn top_of(&self, desktop: &Desktop, space: Option<SpaceId>) -> i32 {
        let items = desktop.items.iter().zip(&self.heights);
        items
            .filter(|(i, _)| i.space() == space)
            .map(|(_, z)| *z)
            .max()
            .unwrap_or(10)
    }
}

/// The sign of a pin with its corner at (`x`, `y`): head, neck, plate and needle, 10 px in all.
pub(crate) fn pin_sign(x: f32, y: f32) -> [Rect; 4] {
    [
        Rect::new(x + 2.5, y, 5.0, 1.2),
        Rect::new(x + 3.3, y + 1.0, 3.4, 3.6),
        Rect::new(x + 1.8, y + 4.6, 6.4, 1.4),
        Rect::new(x + 4.5, y + 6.0, 1.0, 4.0),
    ]
}

#[cfg(test)]
mod tests;
