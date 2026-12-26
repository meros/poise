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

use std::collections::BTreeMap;

use poise_desktop::{
    Badge, Desktop, FrameKind, GroupId, Item, ItemKey, Motion, NoticeStyle, Placement, Preview,
    PreviewKind, Resize, Selection, SpaceId,
};
use poise_math::{LinearRgba, Mat4, Rect, SpringConfig, Squircle, Srgba};
use poise_scene::{
    HeavySides, HitTag, NodeView, SceneGraph, SceneNodeId, SceneNodeKind, TextFont, Transition,
};
use poise_shell::Edges;
use poise_types::{
    EdgeSettings, GlassSurfaceKind, LayerEffects, ShadowsUnder, TabStyle, TextMeasure, TitleAlign,
    TitleBars, TitleClass, WindowDim, WindowId, WindowShadow,
};

use crate::SceneReconciler;
use crate::opening::Opening;
use crate::reconciler::{
    ReconcilerConfig, remove_aux_node, set_node_rect, shadow_rect, update_node_if_changed,
};

/// Height of the tab strip, unless the config sets `titlebar_padding`.
const STRIP_H: f32 = 32.0;
/// Between the strip and the window below it.
const STRIP_GAP: f32 = 2.0;
/// Between the strip's edge and the pills, and between two pills.
const STRIP_INSET: f32 = 4.0;
const PILL_GAP: f32 = 2.0;
const PILL_RADIUS: f32 = 12.0;
/// Room beside the title in a pill.
const PILL_PAD: f32 = 12.0;
/// Size of text on glass, when no font is configured.
const TEXT_PX: f32 = 13.0;

/// A change of state, such as a colour (Posture's `STATE`).
pub(crate) const STATE_MS: f32 = 150.0;
/// How far into it a change of state is in the pass that starts it: one frame at 120 Hz. One that
/// started at its old value drew nothing in that pass, so a key that moved the focus was first
/// shown a frame later, when the clock had moved (`focus_key_to_frame`, 1 ms in v0.8 and 17.5 ms
/// headless in 0.9).
const FIRST_STEP_MS: u64 = 8;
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
/// How long the size shows after the last press of a resize key.
const RESIZE_TAG_MS: u64 = 600;

/// Posture's curves (`crates/tokens/src/motion.rs`).
const STANDARD: [f32; 4] = [0.2, 0.0, 0.0, 1.0];
const DECELERATE: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
const ACCELERATE: [f32; 4] = [0.3, 0.0, 1.0, 1.0];

/// The opacity of a ring that remembers where the focus was.
const QUIET: f32 = 0.78;
/// How strong the ring's colour fills the gaps of a selected container.
const SELECTION_FILL: f32 = 0.62;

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

/// Where a `cubic-bezier(x1, y1, x2, y2)` is at `t`.
fn curve([x1, y1, x2, y2]: [f32; 4], t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let at = |a: f32, b: f32, s: f32| {
        let r = 1.0 - s;
        3.0 * r * r * s * a + 3.0 * r * s * s * b + s * s * s
    };
    let (mut low, mut high) = (0.0_f32, 1.0_f32);
    for _ in 0..18 {
        let mid = (low + high) * 0.5;
        if at(x1, x2, mid) < t {
            low = mid;
        } else {
            high = mid;
        }
    }
    at(y1, y2, (low + high) * 0.5)
}

/// How far a window that opens has come after `t` of its time.
pub(crate) fn arriving(t: f32) -> f32 {
    curve(DECELERATE, t)
}

/// How far a window that closes has come after `t` of its time.
pub(crate) fn leaving(t: f32) -> f32 {
    curve(ACCELERATE, t)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// A value on its way to another one.
#[derive(Debug, Clone, Copy)]
struct Fade<T> {
    from: T,
    to: T,
    since: u64,
    ms: f32,
}

trait Mix: Copy + PartialEq {
    fn mix(a: Self, b: Self, t: f32) -> Self;
}

impl Mix for f32 {
    fn mix(a: Self, b: Self, t: f32) -> Self {
        lerp(a, b, t)
    }
}

impl<T: Mix> Fade<T> {
    /// At `value`, and not moving.
    const fn at(value: T, ms: f32) -> Self {
        Self {
            from: value,
            to: value,
            since: 0,
            ms,
        }
    }

    fn now(&self, now_ms: u64) -> T {
        let t = now_ms.saturating_sub(self.since) as f32 / self.ms;
        if t >= 1.0 || self.from == self.to {
            return self.to;
        }
        T::mix(self.from, self.to, curve(STANDARD, t))
    }

    /// Head for `to` from where it is now, or be there at once.
    fn head(&mut self, to: T, animate: bool, now_ms: u64) {
        if !animate {
            self.from = to;
            self.to = to;
        } else if self.to != to {
            self.from = self.now(now_ms);
            self.to = to;
            self.since = now_ms;
        }
    }

    /// The value to draw now. A fade that is over is [`Self::done`] after this.
    fn draw(&mut self, now_ms: u64) -> T {
        if now_ms.saturating_sub(self.since) as f32 >= self.ms {
            self.from = self.to;
        }
        self.now(now_ms)
    }

    fn done(&self) -> bool {
        self.from == self.to
    }

    /// As [`Self::head`], for a change of state: drawn a first step on in the pass that makes it
    /// ([`FIRST_STEP_MS`]).
    fn head_state(&mut self, to: T, animate: bool, now_ms: u64) {
        let turns = self.to != to;
        self.head(to, animate, now_ms);
        if turns && animate {
            self.since = now_ms.saturating_sub(FIRST_STEP_MS);
        }
    }

    /// As [`Self::head_state`], at the pace `ms`; one that is under way to `to` keeps its own.
    fn head_in(&mut self, to: T, ms: f32, animate: bool, now_ms: u64) {
        let turns = self.to != to;
        self.head_state(to, animate, now_ms);
        if turns {
            self.ms = ms;
        }
    }

    /// Head for `to` beside `lead`, which has been under way for a while, perhaps to its end.
    fn head_beside<L: Mix>(&mut self, to: T, lead: &Fade<L>, animate: bool, now_ms: u64) {
        self.head(to, animate, now_ms);
        self.since = lead.since;
        self.ms = lead.ms;
    }
}

/// A ring: its colour, and how much of it shows.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Ring {
    color: LinearRgba,
    /// The line just outside it ([`outside_line`]).
    line: Paint,
    opacity: f32,
}

fn mix_linear(a: LinearRgba, b: LinearRgba, t: f32) -> LinearRgba {
    if a == b {
        return a;
    }
    let (p, q) = (a.to_oklab(), b.to_oklab());
    poise_math::Oklab {
        l: lerp(p.l, q.l, t),
        a: lerp(p.a, q.a, t),
        b: lerp(p.b, q.b, t),
        alpha: lerp(p.alpha, q.alpha, t),
    }
    .to_linear_rgba()
}

fn mix_paint(a: Paint, b: Paint, t: f32) -> Paint {
    (mix_linear(a.0, b.0, t), lerp(a.1, b.1, t))
}

impl Mix for Ring {
    fn mix(a: Self, b: Self, t: f32) -> Self {
        // One that is not there has no colour to come from.
        let (color, line) = if a.opacity <= 0.0 {
            (b.color, b.line)
        } else if b.opacity <= 0.0 {
            (a.color, a.line)
        } else {
            (
                mix_linear(a.color, b.color, t),
                mix_paint(a.line, b.line, t),
            )
        };
        Self {
            color,
            line,
            opacity: lerp(a.opacity, b.opacity, t),
        }
    }
}

const fn hex(rgb: u32) -> Srgba {
    Srgba::new(
        ((rgb >> 16) & 0xff) as f32 / 255.0,
        ((rgb >> 8) & 0xff) as f32 / 255.0,
        (rgb & 0xff) as f32 / 255.0,
        1.0,
    )
}

const WHITE: Srgba = hex(0xff_ffff);
const BLACK: Srgba = hex(0x00_0000);

/// A colour and how much of it shows.
type Line = (Srgba, f32);

/// A [`Line`] as it is drawn.
type Paint = (LinearRgba, f32);

/// The colours that are not the user's: Posture's neutrals and status colours, for a light or a
/// dark desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Tone {
    /// Text that matters, and other text.
    ink: Srgba,
    ink_soft: Srgba,
    danger: Srgba,
    danger_dot: Srgba,
    warn: Srgba,
    /// The glass, when no material is configured.
    glass: Srgba,
    /// What glass looks like to what is drawn on it.
    glass_seen: Srgba,
    glass_rim: Line,
    hairline: Line,
    /// The faint line on the inside of a window's edge.
    rim: Line,
    /// The pill below the pointer, and that of the active tab.
    hover: f32,
    active: f32,
    /// How light the dot of an agent's tag is.
    dot: f32,
}

impl Mix for Tone {
    fn mix(a: Self, b: Self, t: f32) -> Self {
        // In sRGB, as a cross-fade of two pictures of the text and the glass mixes them.
        let srgb = |a: Srgba, b: Srgba| {
            Srgba::new(
                lerp(a.r, b.r, t),
                lerp(a.g, b.g, t),
                lerp(a.b, b.b, t),
                lerp(a.a, b.a, t),
            )
        };
        let line = |a: Line, b: Line| (srgb(a.0, b.0), lerp(a.1, b.1, t));
        Self {
            ink: srgb(a.ink, b.ink),
            ink_soft: srgb(a.ink_soft, b.ink_soft),
            danger: srgb(a.danger, b.danger),
            danger_dot: srgb(a.danger_dot, b.danger_dot),
            warn: srgb(a.warn, b.warn),
            glass: srgb(a.glass, b.glass),
            glass_seen: srgb(a.glass_seen, b.glass_seen),
            glass_rim: line(a.glass_rim, b.glass_rim),
            hairline: line(a.hairline, b.hairline),
            rim: line(a.rim, b.rim),
            hover: lerp(a.hover, b.hover, t),
            active: lerp(a.active, b.active, t),
            dot: lerp(a.dot, b.dot, t),
        }
    }
}

const LIGHT: Tone = Tone {
    ink: hex(0x28_2624),
    ink_soft: hex(0x4b_4845),
    danger: hex(0x9d_0006),
    danger_dot: hex(0xcc_241d),
    warn: hex(0x9a_5b04),
    glass: hex(0xf6_f3ee),
    glass_seen: hex(0xe4_e2de),
    glass_rim: (WHITE, 0.55),
    hairline: (hex(0x28_2624), 0.20),
    rim: (WHITE, 0.50),
    hover: 0.06,
    active: 0.11,
    dot: 0.50,
};

const DARK: Tone = Tone {
    ink: hex(0xeb_dbb2),
    ink_soft: hex(0xc5_b79a),
    danger: hex(0xfb_6a5a),
    danger_dot: hex(0xcc_241d),
    warn: hex(0xfa_bd2f),
    glass: hex(0x32_302f),
    glass_seen: hex(0x3c_3a38),
    glass_rim: (hex(0xeb_dbb2), 0.10),
    hairline: (BLACK, 0.50),
    rim: (hex(0xeb_dbb2), 0.10),
    hover: 0.06,
    active: 0.13,
    dot: 0.72,
};

fn luminance(c: LinearRgba) -> f32 {
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

/// A see-through fill of `color` that looks, over `backdrop`, as `alpha` does when it is blended
/// in sRGB. Fills are blended in linear light, where the same number is far stronger or weaker.
fn fill(color: Srgba, alpha: f32, backdrop: Srgba) -> LinearRgba {
    let mixed = Srgba::new(
        lerp(backdrop.r, color.r, alpha),
        lerp(backdrop.g, color.g, alpha),
        lerp(backdrop.b, color.b, alpha),
        1.0,
    );
    let (from, to) = (
        luminance(backdrop.to_linear()),
        luminance(color.to_linear()),
    );
    let a = if (to - from).abs() < 1e-3 {
        alpha
    } else {
        ((luminance(mixed.to_linear()) - from) / (to - from)).clamp(0.0, 1.0)
    };
    LinearRgba {
        a,
        ..color.to_linear()
    }
}

/// The line just outside a ring, in the tone the ring is not: it keeps the ring visible on every
/// wallpaper. Light below the luminance where black and white contrast equally.
fn outside_line(ring: LinearRgba) -> Paint {
    if luminance(ring) < 0.18 {
        (LinearRgba::WHITE, 0.60)
    } else {
        (LinearRgba::BLACK, 0.45)
    }
}

/// Every colour of a frame, from the `client.*` colours of the config. Converting them costs more
/// than drawing with them: [`EdgeState::begin`] keeps them for the pass.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Palette {
    ring: LinearRgba,
    /// The line outside the ring.
    ring_line: Paint,
    /// The ring's colour in the gaps of a selected container.
    gaps: LinearRgba,
    quiet: LinearRgba,
    urgent: LinearRgba,
    indicator: LinearRgba,
    /// [`Tone::hairline`] and [`Tone::rim`].
    hairline: Paint,
    rim: Paint,
    tone: Tone,
}

impl Mix for Palette {
    fn mix(a: Self, b: Self, t: f32) -> Self {
        Self {
            ring: mix_linear(a.ring, b.ring, t),
            ring_line: mix_paint(a.ring_line, b.ring_line, t),
            gaps: mix_linear(a.gaps, b.gaps, t),
            quiet: mix_linear(a.quiet, b.quiet, t),
            urgent: mix_linear(a.urgent, b.urgent, t),
            indicator: mix_linear(a.indicator, b.indicator, t),
            hairline: mix_paint(a.hairline, b.hairline, t),
            rim: mix_paint(a.rim, b.rim, t),
            tone: Tone::mix(a.tone, b.tone, t),
        }
    }
}

fn paint((color, opacity): Line) -> Paint {
    (color.to_linear(), opacity)
}

impl Palette {
    fn of(config: &ReconcilerConfig) -> Self {
        let set = match config.edge.settings.tone {
            poise_types::Tone::Auto => None,
            poise_types::Tone::Light => Some(LIGHT),
            poise_types::Tone::Dark => Some(DARK),
        };
        let Some(titles) = &config.titles else {
            let ring = config.focused_border.to_linear_rgba();
            let tone = set.unwrap_or(DARK);
            let (quiet, urgent) = (tone.ink_soft.to_linear(), tone.danger_dot.to_linear());
            return Self::new(ring, quiet, urgent, ring, tone);
        };
        // Borders of windows without focus are near the background: they tell which it is.
        let light = titles.unfocused.child_border.to_linear().to_oklab().l > 0.6;
        let border = |class| titles.colors(class).child_border.to_linear();
        Self::new(
            border(TitleClass::Focused),
            border(TitleClass::FocusedInactive),
            border(TitleClass::Urgent),
            titles.focused.indicator.to_linear(),
            set.unwrap_or(if light { LIGHT } else { DARK }),
        )
    }

    fn new(
        ring: LinearRgba,
        quiet: LinearRgba,
        urgent: LinearRgba,
        indicator: LinearRgba,
        tone: Tone,
    ) -> Self {
        let behind = if luminance(ring) < 0.18 {
            LIGHT.glass_seen
        } else {
            DARK.glass_seen
        };
        Self {
            ring,
            ring_line: outside_line(ring),
            gaps: fill(ring.to_srgba(), SELECTION_FILL, behind),
            quiet,
            urgent,
            indicator,
            hairline: paint(tone.hairline),
            rim: paint(tone.rim),
            tone,
        }
    }
}

/// Height of one row of titles with the room below it.
pub(crate) fn row_height(config: &ReconcilerConfig) -> f32 {
    let font = config.text_measure.as_ref().map_or(0.0, |m| {
        m.line_height(&TextFont::default(), text_px(config))
    });
    let strip = match &config.titles {
        Some(titles) if config.edge.title_padding => titles.bar_height(font),
        // As the default strip has it, at least 4 px above and below the text in its pill.
        _ => STRIP_H.max(font + 4.0 * STRIP_INSET),
    };
    strip.ceil() + STRIP_GAP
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

/// A piece of glass with the line on its edge.
#[derive(Debug, Clone, Default)]
struct Pane {
    glass: Option<SceneNodeId>,
    rim: Option<SceneNodeId>,
}

/// A tag of glass: a dot, and one or two words.
#[derive(Debug, Clone, Default)]
struct TagNodes {
    pane: Pane,
    dot: Option<SceneNodeId>,
    text: Option<SceneNodeId>,
    more: Option<SceneNodeId>,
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
}

impl EdgeWindow {
    fn new(ring: Ring, palette: u32, lift: f32, dim: f32) -> Self {
        Self {
            ring: Fade::at(ring, STATE_MS),
            palette,
            lift: Fade::at(lift, LIFT_MS),
            dim: Fade::at(dim, STATE_MS),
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
            || self.urgent_since.is_some_and(|t| t != BREATHED)
    }
}

/// Something drawn beside the windows that fades in and out: a group node, and what is in it.
#[derive(Debug, Clone, Default)]
struct Panel {
    group: Option<SceneNodeId>,
    pane: Pane,
    solids: [Option<SceneNodeId>; 4],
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

/// The height of the place a carried tile left: below the lowest tile, above the wallpaper.
const Z_WELL: i32 = 9;
/// How dark that place is.
const WELL: f32 = 0.55;

pub(crate) const GROUP: SceneNodeKind = SceneNodeKind::Group {
    offscreen_required: false,
};

/// One tab as drawn.
#[derive(Debug, Clone)]
struct Pill {
    item: ItemKey,
    /// How much of the fill shows.
    fill: Fade<f32>,
    slot: Option<SceneNodeId>,
    /// The frame of a solid one.
    edge: Option<SceneNodeId>,
    dot: Option<SceneNodeId>,
    text: Option<SceneNodeId>,
}

/// The titles of one group as drawn.
#[derive(Debug, Clone, Default)]
struct Strip {
    pane: Pane,
    pills: Vec<Pill>,
    seen: bool,
}

/// What this look drew last, kept by the reconciler.
#[derive(Debug, Clone, Default)]
pub(crate) struct EdgeState {
    windows: BTreeMap<WindowId, EdgeWindow>,
    /// Those of them that [`EdgeWindow::changes`]: it is asked many times in a frame.
    changing: Vec<WindowId>,
    strips: BTreeMap<GroupId, Strip>,
    previews: Vec<((Option<SpaceId>, PreviewKind), Panel)>,
    selection: Panel,
    resize: Panel,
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
    /// How many palettes there have been.
    palettes: u32,
    /// The palette fades in this pass, or ends in it: everything has to be drawn.
    recoloring: bool,
}

impl EdgeState {
    /// Whether something here still changes with time alone.
    pub(crate) fn running(&self) -> bool {
        self.resize_until.is_some()
            || self.palette.is_some_and(|p| !p.done())
            || !self.changing.is_empty()
            || self
                .strips
                .values()
                .any(|s| s.pills.iter().any(|p| !p.fill.done()))
    }

    /// Whether a pass that only moves the clock has nothing to draw on `window`.
    pub(crate) fn at_rest(&self, window: WindowId) -> bool {
        !self.recoloring && !self.changing.contains(&window)
    }

    /// The nodes that are not in a window's group.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = SceneNodeId> + '_ {
        let panels = self.previews.iter().map(|(_, panel)| panel);
        panels
            .chain([&self.selection, &self.resize])
            .filter_map(|panel| panel.group)
            .chain(self.strips.values().flat_map(Strip::nodes))
    }

    /// The group nodes of the previews.
    #[cfg(test)]
    pub(crate) fn preview_groups(&self) -> impl Iterator<Item = SceneNodeId> + '_ {
        self.previews.iter().filter_map(|(_, panel)| panel.group)
    }

    /// The glass of the tag on `window`.
    pub(crate) fn tag_node(&self, window: WindowId) -> Option<SceneNodeId> {
        self.windows.get(&window)?.tag.pane.glass
    }

    /// What lies over `window` while it is dimmed.
    pub(crate) fn dim_node(&self, window: WindowId) -> Option<SceneNodeId> {
        self.windows.get(&window)?.dimmer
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
        self.recoloring = !palette.done();
        self.drawn = Some(palette.draw(now_ms));
        let mut shown = 0;
        let mut chosen = self.opening_seen.unwrap_or(0);
        self.choosing = desktop.overviews.iter().any(|o| o.view.opacity > 0.5);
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
}

/// Where a window is drawn, and how its nodes get there.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Place {
    pub(crate) group: SceneNodeId,
    pub(crate) visible: bool,
    pub(crate) outer: Rect,
    pub(crate) content: Rect,
    pub(crate) border_w: f32,
    /// How far the ring reaches out of `outer`.
    pub(crate) ring_out: f32,
    /// Radius of the outer corners, 0 for sharp ones.
    pub(crate) radius: f32,
    /// How much shows of the window itself (`opacity`).
    pub(crate) opacity: f32,
    /// How much shows of the lines around the window.
    pub(crate) parts: f32,
    pub(crate) animate: bool,
    pub(crate) spring: SpringConfig,
}

/// A material as glass that is `height` high at its smallest.
fn glass_of(config: &BTreeMap<String, LayerEffects>, tone: &Tone, height: f32) -> LayerEffects {
    // Posture's bar, also under the name from when it was swaypplet.
    let own = ["tab-strip", "posture-bar", "swaypplet-bar"]
        .iter()
        .filter_map(|name| config.get(*name))
        .find(|fx| fx.has_backdrop_effect());
    let mut glass = own.cloned().unwrap_or_else(bar_glass);
    if glass.fill_color == "none" || glass.fill_alpha <= 0.0 {
        // The bar paints its fill itself, as a key: here it is the fill.
        if glass.fill_key != "none" && glass.fill_key_alpha > 0.0 {
            glass.fill_color.clone_from(&glass.fill_key);
            glass.fill_alpha = glass.fill_key_alpha;
        } else {
            let [r, g, b] = [tone.glass.r, tone.glass.g, tone.glass.b]
                .map(|c| (c * 255.0).round().clamp(0.0, 255.0) as u8);
            glass.fill_color = format!("#{r:02x}{g:02x}{b:02x}");
            glass.fill_alpha = 0.56;
        }
    }
    glass.bezel = glass.bezel.min((height * 0.5 - 1.0).max(1.0));
    glass
}

/// The material Posture gives its bar, for a config without one.
fn bar_glass() -> LayerEffects {
    LayerEffects {
        liquid_glass: true,
        surface: GlassSurfaceKind::Droplet,
        absorb: 0.0,
        bezel: 18.0,
        contact_angle: 85.0,
        dispersion: 0.012,
        frost: 0.35,
        frost_radius: 18.0,
        lensing: 0.05,
        mask_threshold: 0.4,
        photochromic: 0.89,
        reflect_blur: 0.07,
        reflection: 0.08,
        refraction: 1.56,
        samples: 8.0,
        shine: 4096.0,
        specular: 0.0,
        tail: 0.25,
        tail_length: 0.15,
        thickness: 84.0,
        ..LayerEffects::default()
    }
}

/// One node: made when it is missing, written when it changed.
#[derive(Debug, Clone)]
pub(crate) struct Draw {
    kind: SceneNodeKind,
    rect: Rect,
    z: i32,
    opacity: f32,
    clip: Option<Squircle>,
}

impl Draw {
    pub(crate) fn new(kind: SceneNodeKind, rect: Rect, z: i32) -> Self {
        Self {
            kind,
            rect,
            z,
            opacity: 1.0,
            clip: None,
        }
    }

    pub(crate) fn solid(color: LinearRgba, rect: Rect, z: i32) -> Self {
        Self::new(SceneNodeKind::SolidRect { color }, rect, z)
    }

    /// A line `thickness` wide on the inside of `rect`.
    pub(crate) fn outline(color: LinearRgba, thickness: f32, rect: Rect, z: i32) -> Self {
        Self::new(
            SceneNodeKind::HaloOutline {
                color,
                thickness,
                rim_highlight: 0.0,
                heavy: None,
            },
            rect,
            z,
        )
    }

    fn line((color, opacity): Paint, rect: Rect, z: i32) -> Self {
        Self::outline(color, 1.0, rect, z).opacity(opacity)
    }

    /// It is the title of `window`.
    pub(crate) fn naming(mut self, window: Option<WindowId>) -> Self {
        self.kind = self.kind.naming(window);
        self
    }

    pub(crate) const fn opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }

    /// Round corners as circles are, for what is not a window.
    pub(crate) fn round(self, radius: f32) -> Self {
        self.clip((radius > 0.0).then(|| Squircle::new(radius, 2.0)))
    }

    const fn clip(mut self, clip: Option<Squircle>) -> Self {
        self.clip = clip;
        self
    }

    /// Put it under `parent`; its rect jumps, or moves with `spring`.
    pub(crate) fn put(
        self,
        scene: &mut SceneGraph,
        parent: SceneNodeId,
        slot: &mut Option<SceneNodeId>,
        visible: bool,
        spring: Option<SpringConfig>,
    ) -> SceneNodeId {
        let id = match *slot {
            Some(id) if scene.get(id).is_some() => id,
            _ => {
                let id = scene.add_node(parent, self.kind.clone(), self.rect);
                *slot = Some(id);
                id
            }
        };
        update_node_if_changed(
            scene,
            id,
            visible && self.opacity > 0.001,
            self.z,
            self.opacity,
            None,
            self.clip,
            Mat4::IDENTITY,
            self.kind,
        );
        let still = SpringConfig::snappy();
        set_node_rect(
            scene,
            id,
            self.rect,
            spring.is_some(),
            spring.unwrap_or(still),
        );
        id
    }
}

/// What a pane or a tag is drawn with.
struct Brush<'a> {
    glass: &'a BTreeMap<String, LayerEffects>,
    tone: Tone,
    measure: Option<&'a dyn TextMeasure>,
    text_px: f32,
}

impl Brush<'_> {
    #[allow(clippy::too_many_arguments)] // Where, what and how it moves: all of them differ.
    fn pane(
        &self,
        scene: &mut SceneGraph,
        parent: SceneNodeId,
        pane: &mut Pane,
        rect: Rect,
        radius: f32,
        z: i32,
        visible: bool,
        spring: Option<SpringConfig>,
    ) {
        let radius = radius.min(rect.h * 0.5).min(rect.w * 0.5).max(0.0);
        let kind = SceneNodeKind::LiquidGlassRect {
            material: Box::new(glass_of(self.glass, &self.tone, rect.h.min(rect.w))),
            radii: [radius; 4],
            feather: 0.75,
        };
        Draw::new(kind, rect, z).put(scene, parent, &mut pane.glass, visible, spring);
        Draw::line(paint(self.tone.glass_rim), rect, z)
            .round(radius)
            .put(scene, parent, &mut pane.rim, visible, spring);
    }

    fn text_width(&self, text: &str, font: &TextFont) -> f32 {
        self.measure
            .map_or(text.chars().count() as f32 * self.text_px * 0.55, |m| {
                m.text_width(text, font, self.text_px)
            })
            .ceil()
    }

    fn label(&self, text: &str, color: LinearRgba, weight: u16, rect: Rect, z: i32) -> Draw {
        Draw::new(
            SceneNodeKind::TextLabel {
                text: text.to_string(),
                color,
                font_size: self.text_px,
                font: TextFont::default().with_weight(weight),
                names: None,
            },
            rect,
            z,
        )
    }

    /// How wide a tag with these parts is.
    fn tag_width(&self, dot: bool, text: &str, more: &str) -> f32 {
        let font = TextFont::default().with_weight(500);
        let mut width = 26.0 + self.text_width(text, &font);
        if dot {
            width += 16.0;
        }
        if !more.is_empty() {
            width += 8.0 + self.text_width(more, &font);
        }
        width
    }

    /// A tag 28 high in `rect`.
    #[allow(clippy::too_many_arguments)] // As `pane`.
    fn tag(
        &self,
        scene: &mut SceneGraph,
        parent: SceneNodeId,
        nodes: &mut TagNodes,
        rect: Rect,
        (dot, text, more): (Option<LinearRgba>, &str, &str),
        z: i32,
        visible: bool,
        spring: Option<SpringConfig>,
    ) {
        self.pane(
            scene,
            parent,
            &mut nodes.pane,
            rect,
            rect.h * 0.5,
            z,
            visible,
            spring,
        );
        let font = TextFont::default().with_weight(500);
        let mut x = rect.x + 13.0;
        if let Some(color) = dot {
            let at = Rect::new(x, rect.y + (rect.h - 8.0) * 0.5, 8.0, 8.0);
            Draw::solid(color, at, z + 1).round(4.0).put(
                scene,
                parent,
                &mut nodes.dot,
                visible,
                spring,
            );
            x += 16.0;
        } else {
            remove_aux_node(scene, &mut nodes.dot);
        }
        let ink = self.tone.ink.to_linear();
        for (words, opacity, slot) in [(text, 1.0, &mut nodes.text), (more, 0.6, &mut nodes.more)] {
            if words.is_empty() {
                remove_aux_node(scene, slot);
                continue;
            }
            // One pixel to spare, so that rounding never cuts the last letter.
            let width = self.text_width(words, &font) + 1.0;
            let at = Rect::new(x, rect.y, width, rect.h);
            self.label(words, ink, 500, at, z + 1)
                .opacity(opacity)
                .put(scene, parent, slot, visible, spring);
            x += width + 7.0;
        }
    }
}

fn remove_pane(scene: &mut SceneGraph, pane: &mut Pane) {
    remove_aux_node(scene, &mut pane.glass);
    remove_aux_node(scene, &mut pane.rim);
}

fn remove_tag(scene: &mut SceneGraph, tag: &mut TagNodes) {
    remove_pane(scene, &mut tag.pane);
    for slot in [&mut tag.dot, &mut tag.text, &mut tag.more] {
        remove_aux_node(scene, slot);
    }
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

    /// Text that matters, other text, and text on a fill of the first, on that surface.
    pub(crate) fn label_colors(&self) -> (LinearRgba, LinearRgba, LinearRgba) {
        let tone = self.palette().tone;
        let [ink, soft, paper] = [tone.ink, tone.ink_soft, tone.glass].map(Srgba::to_linear);
        (ink, soft, paper)
    }

    pub(crate) fn notice_style(&self) -> NoticeStyle {
        let (ink, soft, paper) = self.label_colors();
        NoticeStyle {
            paper,
            ink,
            soft,
            accent: self.palette().tone.danger.to_linear(),
            radius: 10.0,
            font: TextFont::default(),
            font_size: text_px(&self.config),
        }
    }

    pub(crate) fn label_width(&self, text: &str, font: &TextFont) -> f32 {
        self.brush(&BTreeMap::new()).text_width(text, font)
    }

    pub(crate) fn words(&self, text: &str, color: LinearRgba, font: &TextFont, rect: Rect) -> Draw {
        let kind = SceneNodeKind::TextLabel {
            text: text.to_string(),
            color,
            font_size: text_px(&self.config),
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
            measure: self.config.text_measure.as_deref(),
            text_px: text_px(&self.config),
        }
    }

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
        match self.spring_for(Motion::SettleFast) {
            Transition::Spring(spring) => Some(spring),
            _ => None,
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
        let crossing = p.lifted && moving;
        let allowed = style.shadows && p.frame.style.shadow != Some(false) && !fullscreen;
        // A window that the pointer resizes stays where it is.
        let resized = desktop.resize.is_some_and(|r| r.held);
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
        // The new window is not drawn yet, and this one has not made room for it.
        let waits = self.settle.is_held(p.window);
        let w = self
            .edge
            .windows
            .entry(p.window)
            .or_insert_with(|| EdgeWindow::new(ring, palettes, lift, dim));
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
        let changes = w.changes();
        if changes != self.edge.changing.contains(&p.window) {
            if changes {
                self.edge.changing.push(p.window);
            } else {
                self.edge.changing.retain(|w| *w != p.window);
            }
        }
        EdgeFrame {
            heavy: heavy.map(Box::new),
            ring: ring.color,
            ring_line: ring.line,
            ring_opacity: ring.opacity * breath,
            shadow,
            contact,
            dim: (dim_color, dim),
        }
    }

    /// Draw the lines, the marks and the tags of `p` in its group.
    pub(crate) fn draw_edge_window(
        &mut self,
        scene: &mut SceneGraph,
        p: &Placement,
        frame: &EdgeFrame,
        at: &Place,
        glass: &BTreeMap<String, LayerEffects>,
    ) {
        let Some(mut w) = self.edge.windows.remove(&p.window) else {
            return;
        };
        let palette = self.palette();
        let tone = palette.tone;
        let spring = at.animate.then_some(at.spring);
        let framed = at.visible && at.parts > 0.001 && at.border_w > 0.0;
        let config = &self.config;
        let shape = |radius: f32| (radius > 0.0).then(|| config.window_corner(radius));
        // A sharp corner stays sharp on the lines around it.
        let around = |radius: f32| shape(if radius > 0.0 { radius + 1.0 } else { 0.0 });
        let inner = (at.radius - at.border_w).max(0.0);
        let parts = at.parts * at.opacity;
        let lines = if config.edge.settings.lines {
            parts
        } else {
            0.0
        };

        // The line outside the ring takes no room: it lies in the gap.
        let (color, strength) = frame.ring_line;
        Draw::line(
            (color, strength * frame.ring_opacity * lines),
            at.outer.expand(1.0 + at.ring_out),
            0,
        )
        .clip(around(at.radius + at.ring_out))
        .put(scene, at.group, &mut w.line, framed, spring);
        // The hairline lies under the ring, on the inside of the room that the ring has.
        let (color, strength) = palette.hairline;
        Draw::line((color, strength * lines), at.content.expand(1.0), 0)
            .clip(around(inner))
            .put(
                scene,
                at.group,
                &mut w.hairline,
                framed && frame.ring_opacity < 0.999,
                spring,
            );
        // Beside the ring it would be a second line.
        let (rim, strength) = palette.rim;
        let rim = (rim, strength * (1.0 - frame.ring_opacity) * lines);
        Draw::line(rim, at.content, 2)
            .clip(shape(inner))
            .put(scene, at.group, &mut w.rim, framed, spring);

        let contact = SceneNodeKind::WindowShadow {
            color: frame.contact.color,
            blur_radius: frame.contact.blur_radius,
            offset: frame.contact.offset,
        };
        Draw::new(contact, shadow_rect(at.outer, &frame.contact), -1)
            .opacity(at.opacity)
            .clip(shape(at.radius))
            .put(
                scene,
                at.group,
                &mut w.contact,
                at.visible && frame.contact.color.a > 0.001,
                spring,
            );

        // Over the content, and nothing at all where nothing is dimmed.
        let (color, strength) = frame.dim;
        if strength > 0.001 {
            let over = dimming(color, strength);
            Draw::solid(LinearRgba { a: 1.0, ..over }, at.content, 1)
                .opacity(over.a * at.opacity)
                .clip(shape(inner))
                .put(scene, at.group, &mut w.dimmer, at.visible, spring);
        } else {
            remove_aux_node(scene, &mut w.dimmer);
        }

        let brush = self.brush(glass);
        if p.sticky && framed {
            let pin = Rect::new(at.outer.center().x - 12.0, at.outer.y - 8.0, 24.0, 16.0);
            brush.pane(scene, at.group, &mut w.pin, pin, 8.0, 4, true, spring);
            let (x, y) = (pin.x + 7.0, pin.y + 3.0);
            // Head, neck, plate and needle, 10 px in all.
            let parts = [
                Rect::new(x + 2.5, y, 5.0, 1.2),
                Rect::new(x + 3.3, y + 1.0, 3.4, 3.6),
                Rect::new(x + 1.8, y + 4.6, 6.4, 1.4),
                Rect::new(x + 4.5, y + 6.0, 1.0, 4.0),
            ];
            for (rect, slot) in parts.into_iter().zip(&mut w.pin_parts) {
                Draw::solid(tone.ink.to_linear(), rect, 5)
                    .round(0.5)
                    .put(scene, at.group, slot, true, spring);
            }
        } else {
            remove_pane(scene, &mut w.pin);
            for slot in &mut w.pin_parts {
                remove_aux_node(scene, slot);
            }
        }

        // What an agent does here, in the corner where text rarely is.
        let badge = p.frame.style.badge.as_ref().filter(|_| framed);
        let tag = badge.and_then(|badge| {
            let text = sentence(&badge.text);
            let width = brush.tag_width(true, &text, "");
            let fits = width + 28.0 <= at.content.w && at.content.h >= 70.0;
            fits.then_some((badge, text, width))
        });
        if let Some((badge, text, width)) = tag {
            let rect = Rect::new(
                at.outer.right() - 14.0 - width,
                at.outer.bottom() - 14.0 - 28.0,
                width,
                28.0,
            );
            let words = (Some(badge_dot(badge, &tone)), text.as_str(), "");
            brush.tag(scene, at.group, &mut w.tag, rect, words, 4, true, spring);
        } else {
            remove_tag(scene, &mut w.tag);
        }
        self.edge.windows.insert(p.window, w);
    }

    /// The titles of each group that shows them: a capsule of glass, and a pill for each tab.
    pub(crate) fn draw_edge_strips(
        &mut self,
        desktop: &Desktop,
        glass: &BTreeMap<String, LayerEffects>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        self.step_strip_flights(desktop, scene, now_ms);
        let mut strips = std::mem::take(&mut self.edge.strips);
        for strip in strips.values_mut() {
            strip.seen = false;
        }
        let brush = self.brush(glass);
        let tone = brush.tone;
        // The fills fade by themselves.
        let ahead = self.palette_ahead().tone;
        let align = self.config.edge.title_align;
        let solid = (self.config.edge.settings.tabs == TabStyle::Solid)
            .then(|| self.config.titles.unwrap_or_default());
        let ring_ms = self.config.ring_ms();
        let turns = self.config.animate_layout && ring_ms > 0.0;
        let pad = match &self.config.titles {
            Some(titles) if self.config.edge.title_padding => {
                (titles.padding_h - STRIP_INSET).max(4.0)
            }
            _ => PILL_PAD,
        };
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
            // In a picture they glide as the windows there do.
            let glides = parent == scene.root
                || flight.is_some()
                || travels
                || (g.space.and_then(|s| desktop.space(s))).is_some_and(|s| s.picture.is_some());
            let z = self.heights[index];
            let bar = Rect::new(
                g.outer.x,
                g.outer.y,
                g.outer.w,
                (g.body.y - g.outer.y - STRIP_GAP).max(1.0),
            );
            let fresh = !strips.contains_key(&g.id);
            let strip = strips.entry(g.id).or_default();
            strip.seen = true;
            let spring = match self.spring_for(g.motion) {
                Transition::Spring(spring) if glides && !fresh => Some(spring),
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
                    .round(16.0)
                    .put(scene, parent, &mut strip.pane.glass, true, spring);
                Draw::line((colors.border.to_linear(), 1.0), bar, z)
                    .round(16.0)
                    .put(scene, parent, &mut strip.pane.rim, true, spring);
            } else {
                brush.pane(scene, parent, &mut strip.pane, bar, 16.0, z, true, spring);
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
                let shows = if slot.active {
                    ahead.active
                } else if hovered {
                    ahead.hover
                } else {
                    0.0
                };
                let known = old.iter().position(|p| p.item == slot.item);
                let mut pill = known.map_or_else(
                    || Pill {
                        item: slot.item,
                        fill: Fade::at(shows, STATE_MS),
                        slot: None,
                        edge: None,
                        dot: None,
                        text: None,
                    },
                    |known| old.swap_remove(known),
                );
                let spring = spring.filter(|_| known.is_some());
                pill.fill.head_in(shows, ring_ms, turns, now_ms);
                let filled = pill.fill.draw(now_ms);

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
                        None => fill(tone.ink, filled, tone.glass_seen),
                    },
                };
                let radius = PILL_RADIUS.min(rect.h * 0.5).min(rect.w * 0.5);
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
                } else {
                    remove_aux_node(scene, &mut pill.edge);
                }
                let tag = HitTag::Shell(Self::tab_tag(g.id, slot.item));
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
                let (weight, ink) = if slot.urgent {
                    (600, tone.danger)
                } else if slot.focused {
                    (600, tone.ink)
                } else if slot.active {
                    (400, tone.ink)
                } else {
                    (400, tone.ink_soft)
                };
                let ink = colors.map_or(ink, |c| c.text);
                let font = TextFont::default().with_weight(weight);
                let dot_w = if dot.is_some() { 14.0 } else { 0.0 };
                let pad = pad.min(rect.w * 0.25);
                let text_w = brush.text_width(&slot.label, &font) + 1.0;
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
                brush
                    .label(&slot.label, ink.to_linear(), weight, label, z + 3)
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

    /// Take the titles of `group` out of the picture they are drawn in, all under one node that is
    /// shown by a view, and give that. `None`: none are drawn.
    pub(crate) fn lift_strip(
        &self,
        group: GroupId,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> Option<SceneNodeId> {
        let nodes: Vec<SceneNodeId> = self.edge.strips.get(&group)?.nodes();
        let first = nodes.iter().find_map(|id| scene.get(*id))?;
        let (parent, rect) = (first.parent?, first.local_rect);
        let holder = scene.add_node(parent, GROUP, rect);
        let (rest, at) = (NodeView::REST, rect.center());
        scene.move_view(holder, rest, at, Transition::Jump, now_ms);
        for id in nodes {
            scene.reparent(id, holder);
        }
        scene.reparent_view(holder, scene.root);
        Some(holder)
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
        self.draw_edge_resize(desktop, glass, bounds, scene, now_ms);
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
            let width = brush.tag_width(false, &size, &share);
            let tag = tag_place(&resize, [upright, level], width, bounds(rect));
            brush.tag(
                scene,
                group,
                &mut panel.tag,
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
}

impl Pill {
    fn nodes(&self) -> impl Iterator<Item = SceneNodeId> + use<> {
        [self.slot, self.edge, self.dot, self.text]
            .into_iter()
            .flatten()
    }
}

impl Strip {
    fn nodes(&self) -> Vec<SceneNodeId> {
        [self.pane.glass, self.pane.rim]
            .into_iter()
            .flatten()
            .chain(self.pills.iter().flat_map(Pill::nodes))
            .collect()
    }
}

/// The marks on the edges that a resize moves: on an upright edge, and on a level one. Each is 96
/// long, less on a short edge, and as wide as the gap and one pixel on both sides of it.
fn seams(r: &Resize) -> [Option<Rect>; 2] {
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

/// Where the tag with the size goes: beside the held edge, on the side with room in `bounds`.
fn tag_place(r: &Resize, [upright, level]: [Option<Rect>; 2], width: f32, bounds: Rect) -> Rect {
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

/// What lies over a window to dim it by `strength`. The renderer mixes it in linear light, where a
/// number darkens much less than the same number does in sRGB, where SwayFX mixes. This one comes out
/// as in sRGB: exactly on black and white content, close to it between them.
fn dimming(color: Srgba, strength: f32) -> LinearRgba {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_take_the_glass_of_the_bar_under_either_name() {
        // Each glass is told by its frost.
        let frost = |names: &[(&str, f32)]| {
            let config = names.iter().map(|&(name, frost)| {
                let glass = LayerEffects {
                    frost,
                    ..bar_glass()
                };
                (name.to_string(), glass)
            });
            glass_of(&config.collect(), &DARK, 32.0).frost
        };
        let (strip, new, old) = (
            ("tab-strip", 0.1),
            ("posture-bar", 0.2),
            ("swaypplet-bar", 0.3),
        );
        assert_eq!(frost(&[new]), 0.2);
        assert_eq!(frost(&[old]), 0.3);
        assert_eq!(frost(&[old, new]), 0.2);
        assert_eq!(frost(&[old, new, strip]), 0.1);
        assert_eq!(frost(&[]), bar_glass().frost);
    }

    #[test]
    fn a_flat_window_casts_none_of_the_shadow_that_the_config_shapes() {
        let own = WindowShadow {
            color: Srgba::new(0.0, 0.0, 0.0, 0.6),
            inactive_color: Some(Srgba::new(0.0, 0.0, 0.0, 0.4)),
            ..WindowShadow::default()
        };
        let style = EdgeStyle {
            shadows: true,
            shadow: Some(own),
            ..EdgeStyle::default()
        };
        for (focused, full) in [(true, 0.6), (false, 0.4)] {
            for (lift, want) in [(0.0, 0.0), (1.0, full)] {
                let [main, contact] = shadows(&style, lift, focused);
                assert_eq!(
                    main.color_for(focused).a,
                    want,
                    "lift {lift}, focused {focused}"
                );
                assert_eq!(contact.color_for(focused).a, 0.0);
            }
        }
    }

    #[test]
    fn the_outside_line_is_in_the_other_tone() {
        // Posture's accent step 11 in light and in dark, and the accent of the dark config.
        let light = poise_math::Oklch::new(0.45, 0.08, 155.0, 1.0).to_linear_rgba();
        let dark = poise_math::Oklch::new(0.84, 0.09, 150.0, 1.0).to_linear_rgba();
        assert_eq!(outside_line(light), (WHITE.to_linear(), 0.60));
        assert_eq!(outside_line(dark), (BLACK.to_linear(), 0.45));
        assert_eq!(
            outside_line(hex(0x68_9d6a).to_linear()),
            (BLACK.to_linear(), 0.45)
        );
    }

    #[test]
    fn the_ring_is_seen_over_every_grey() {
        // The ring against what is just outside it, as measured for the design (2.51 and 2.12).
        for (l, c, h, least) in [(0.45, 0.08, 155.0, 2.4), (0.84, 0.09, 150.0, 2.0)] {
            let ring = poise_math::Oklch::new(l, c, h, 1.0).to_linear_rgba();
            let (line, alpha) = outside_line(ring);
            for grey in 0..=255_u8 {
                let g = f32::from(grey) / 255.0;
                let over = lerp(g, line.r, alpha);
                let outside = luminance(Srgba::new(over, over, over, 1.0).to_linear());
                let ring = luminance(ring);
                let contrast = (ring.max(outside) + 0.05) / (ring.min(outside) + 0.05);
                assert!(contrast >= least, "grey {grey}: {contrast}");
            }
        }
    }

    #[test]
    fn a_fill_looks_as_it_does_in_srgb() {
        for tone in [&LIGHT, &DARK] {
            let f = fill(tone.ink, tone.active, tone.glass_seen);
            let backdrop = tone.glass_seen.to_linear();
            let drawn = lerp(backdrop.g, f.g, f.a);
            let wanted = Srgba::new(
                0.0,
                lerp(tone.glass_seen.g, tone.ink.g, tone.active),
                0.0,
                1.0,
            )
            .to_linear()
            .g;
            assert!((drawn - wanted).abs() < 0.01, "{drawn} {wanted}");
        }
    }

    #[test]
    fn an_urgent_ring_breathes_twice_and_then_holds_still() {
        assert!(breath(1000, 1000) > 0.99);
        assert!(breath(1000, 1550) < 0.26);
        assert!(breath(1000, 2650) < 0.26);
        assert!(breath(1000, 3200) > 0.99);
        assert!(breath(1000, 90_000) > 0.99);
    }

    #[test]
    fn curves_start_and_end_where_they_should_and_never_turn() {
        for c in [STANDARD, DECELERATE, ACCELERATE] {
            let mut last = 0.0;
            for i in 0..=50 {
                let v = curve(c, i as f32 / 50.0);
                assert!(v >= last - 1e-3 && v <= 1.0 + 1e-3, "{c:?} {i} {v}");
                last = v;
            }
            assert!((last - 1.0).abs() < 1e-3);
        }
        assert!(curve(DECELERATE, 0.3) > 0.6 && curve(ACCELERATE, 0.5) < 0.5);
    }

    #[test]
    fn only_what_is_loose_has_a_shadow() {
        assert!(shadow_parts(0.0).iter().all(|(alpha, ..)| *alpha == 0.0));
        assert_eq!(shadow_parts(1.0), [(0.26, 26.0, 8.0), (0.22, 3.0, 1.0)]);
        let [main, contact] = shadow_parts(2.0);
        assert!((main.0 - 0.42).abs() < 1e-6 && main.1 == 60.0 && main.2 == 22.0);
        assert!((contact.0 - 0.20).abs() < 1e-6 && contact.1 == 6.0 && contact.2 == 2.0);
    }

    fn resize(edges: Edges) -> Resize {
        Resize {
            space: None,
            rect: Rect::new(4.0, 4.0, 640.0, 850.0),
            edges,
            gap: 4.0,
            share: Some(0.45),
            held: true,
            serial: 0,
        }
    }

    #[test]
    fn the_seam_lies_in_the_gap_and_the_tag_beside_it() {
        let screen = Rect::new(0.0, 0.0, 1440.0, 900.0);
        let right = resize(Edges {
            right: true,
            ..Edges::NONE
        });
        let marks = seams(&right);
        assert_eq!(marks, [Some(Rect::new(643.0, 381.0, 6.0, 96.0)), None]);
        let tag = tag_place(&right, marks, 120.0, screen);
        assert_eq!(tag, Rect::new(666.0, 415.0, 120.0, 28.0));
        // No room on the right: on the other side.
        let narrow = Rect::new(0.0, 0.0, 700.0, 900.0);
        assert!(tag_place(&right, marks, 120.0, narrow).right() < 643.0);
    }

    #[test]
    fn a_fade_that_turns_round_starts_where_it_is() {
        let mut fade = Fade::at(0.0_f32, 100.0);
        fade.head(1.0, true, 1000);
        let half = fade.now(1030);
        assert!(half > 0.0 && half < 1.0);
        fade.head(0.0, true, 1030);
        assert!((fade.now(1030) - half).abs() < 1e-6);
        assert!(fade.draw(1100) > 0.0 && !fade.done());
        assert!(fade.draw(1130) == 0.0 && fade.done());
    }

    #[test]
    fn a_change_of_state_shows_a_first_step_at_once() {
        let mut ring = Fade::at(0.0_f32, STATE_MS);
        ring.head_in(1.0, STATE_MS, true, 1000);
        let first = ring.draw(1000);
        assert!(first > 0.0 && first < 1.0, "{first}");
        assert!(ring.draw(1000 + STATE_MS as u64) == 1.0 && ring.done());
        // At rest it is there at once, as before.
        ring.head_in(0.0, STATE_MS, false, 2000);
        assert!(ring.draw(2000) == 0.0 && ring.done());
    }

    #[test]
    fn what_was_hidden_joins_a_fade_where_the_others_are() {
        let mut lead = Fade::at(0.0_f32, PALETTE_MS);
        let mut seen = Fade::at(0.0_f32, STATE_MS);
        let mut hidden = seen;
        lead.head(1.0, true, 1000);
        seen.head_beside(1.0, &lead, true, 1000);
        assert_eq!(seen.now(1200), lead.now(1200));
        hidden.head_beside(1.0, &lead, true, 1200);
        assert_eq!(hidden.now(1200), lead.now(1200));
        // Shown long after, it is there at once.
        let mut late = Fade::at(0.0_f32, STATE_MS);
        late.head_beside(1.0, &lead, true, 90_000);
        assert!(late.draw(90_000) == 1.0 && late.done());
        // A change of focus is quick again.
        seen.head_in(0.0, STATE_MS, true, 2000);
        assert_eq!(seen.now(2150), 0.0);
    }

    #[test]
    fn the_ends_of_a_palette_fade_are_exact() {
        let palette = |tone: Tone, ring: u32| {
            let c = |rgb| hex(rgb).to_linear();
            Palette::new(c(ring), c(0xa8_9984), c(0xcc_241d), c(ring), tone)
        };
        let (dark, light) = (palette(DARK, 0xa0_dcac), palette(LIGHT, 0x2f_5d3a));
        let mut fade = Fade::at(dark, PALETTE_MS);
        fade.head(light, true, 1000);
        let start = fade.draw(1000);
        assert_eq!(start.tone, dark.tone);
        assert!((start.ring.g - dark.ring.g).abs() < 1e-3);
        let half = fade.draw(1100);
        assert!(half != dark && half != light);
        assert_eq!(fade.draw(1500), light);
        assert!(fade.done());
    }

    #[test]
    fn dimming_is_as_strong_as_its_number_says() {
        let black = Srgba::new(0.0, 0.0, 0.0, 1.0);
        for part in [0.1, 0.35, 0.8, 1.0] {
            let over = dimming(black, part);
            for content in [0.2, 0.5, 0.95, 1.0] {
                let under = Srgba::new(content, content, content, 1.0).to_linear().r;
                let seen = LinearRgba::new(under * (1.0 - over.a), 0.0, 0.0, 1.0);
                let want = content * (1.0 - part);
                assert!((seen.to_srgba().r - want).abs() < 0.03, "{part} {content}");
            }
        }
        // Red over black content is that part of the red.
        let over = dimming(hex(0x90_0000), 0.5);
        let seen = LinearRgba::new(over.r * over.a, 0.0, 0.0, 1.0).to_srgba();
        assert!((seen.r - 0.5 * f32::from(0x90_u8) / 255.0).abs() < 1e-3);
        assert_eq!(dimming(black, 0.0).a, 0.0);
    }

    #[test]
    fn tags_speak_in_sentences() {
        assert_eq!(sentence("needs_approval"), "Needs approval");
        assert_eq!(sentence(""), "");
    }
}
