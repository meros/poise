//! The colours of the look, in light and in dark.

use poise_math::{LinearRgba, Srgba};
use poise_types::{StyledPart, TitleClass};

use super::BLACK;
use super::fade::{Mix, lerp};
use super::styles::Styles;
use crate::reconciler::ReconcilerConfig;

pub(super) const WHITE: Srgba = hex(0xff_ffff);

/// How strong the ring's colour fills the gaps of a selected container.
const SELECTION_FILL: f32 = 0.62;

/// A ring: its colour, and how much of it shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Ring {
    pub(super) color: LinearRgba,
    /// The line just outside it ([`outside_line`]).
    pub(super) line: Paint,
    pub(super) opacity: f32,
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

/// The colours that are not the user's: Posture's neutrals and status colours, for a light or a
/// dark desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Tone {
    /// Text that matters, and other text.
    pub(super) ink: Srgba,
    pub(super) ink_soft: Srgba,
    pub(super) danger: Srgba,
    pub(super) danger_dot: Srgba,
    pub(super) warn: Srgba,
    /// The glass, when no material is configured.
    pub(super) glass: Srgba,
    /// What glass looks like to what is drawn on it.
    pub(super) glass_seen: Srgba,
    pub(super) glass_rim: Line,
    pub(super) hairline: Line,
    /// The faint line on the inside of a window's edge.
    pub(super) rim: Line,
    /// The pill below the pointer, and that of the active tab.
    pub(super) hover: f32,
    pub(super) active: f32,
    /// How light the dot of an agent's tag is.
    pub(super) dot: f32,
    /// How much of the ink is in the line around a card, in a button on it, and in one below the
    /// pointer.
    pub(super) card_line: f32,
    pub(super) button: f32,
    pub(super) pressed: f32,
}

impl Tone {
    /// The light or the dark one, as the config says or as its colours tell.
    pub(super) fn of(config: &ReconcilerConfig) -> Self {
        match (config.edge.settings.tone, &config.titles) {
            (poise_types::Tone::Light, _) => LIGHT,
            (poise_types::Tone::Dark, _) | (_, None) => DARK,
            // Borders of windows without focus are near the background: they tell which it is.
            (poise_types::Tone::Auto, Some(titles)) => {
                if titles.unfocused.child_border.to_linear().to_oklab().l > 0.6 {
                    LIGHT
                } else {
                    DARK
                }
            }
        }
    }

    /// With the colours that `poise_style title` sets.
    fn for_titles(self, config: &ReconcilerConfig) -> Self {
        if config.parts.is_empty() {
            return self;
        }
        let title = Styles::of(None, StyledPart::Title, config);
        // Behind the title of a floating window is nothing to see through to.
        let glass = title.tinted.then_some(Srgba {
            a: 1.0,
            ..title.fill
        });
        Self {
            glass: glass.unwrap_or(self.glass),
            glass_seen: glass.unwrap_or(self.glass_seen),
            ink: title.text,
            ink_soft: title.text_soft,
            danger: title.danger,
            ..self
        }
    }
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
            card_line: lerp(a.card_line, b.card_line, t),
            button: lerp(a.button, b.button, t),
            pressed: lerp(a.pressed, b.pressed, t),
        }
    }
}

pub(super) const LIGHT: Tone = Tone {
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
    card_line: 0.10,
    button: 0.03,
    pressed: 0.09,
};

pub(super) const DARK: Tone = Tone {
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
    card_line: 0.35,
    button: 0.17,
    pressed: 0.33,
};

/// Every colour of a frame, from the `client.*` colours of the config. Converting them costs more
/// than drawing with them: [`EdgeState::begin`] keeps them for the pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Palette {
    pub(super) ring: LinearRgba,
    /// The line outside the ring.
    pub(super) ring_line: Paint,
    /// The ring's colour in the gaps of a selected container.
    pub(super) gaps: LinearRgba,
    pub(super) quiet: LinearRgba,
    pub(super) urgent: LinearRgba,
    pub(super) indicator: LinearRgba,
    /// [`Tone::hairline`] and [`Tone::rim`].
    pub(super) hairline: Paint,
    pub(super) rim: Paint,
    pub(super) tone: Tone,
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

impl Palette {
    pub(super) fn of(config: &ReconcilerConfig) -> Self {
        let tone = Tone::of(config).for_titles(config);
        let Some(titles) = &config.titles else {
            let ring = config.focused_border.to_linear_rgba();
            let (quiet, urgent) = (tone.ink_soft.to_linear(), tone.danger_dot.to_linear());
            return Self::new(ring, quiet, urgent, ring, tone);
        };
        let border = |class| titles.colors(class).child_border.to_linear();
        Self::new(
            border(TitleClass::Focused),
            border(TitleClass::FocusedInactive),
            border(TitleClass::Urgent),
            titles.focused.indicator.to_linear(),
            tone,
        )
    }

    pub(super) fn new(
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

/// A colour and how much of it shows.
type Line = (Srgba, f32);

/// A [`Line`] as it is drawn.
pub(super) type Paint = (LinearRgba, f32);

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

pub(super) const fn hex(rgb: u32) -> Srgba {
    Srgba::new(
        ((rgb >> 16) & 0xff) as f32 / 255.0,
        ((rgb >> 8) & 0xff) as f32 / 255.0,
        (rgb & 0xff) as f32 / 255.0,
        1.0,
    )
}

pub(super) fn luminance(c: LinearRgba) -> f32 {
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

pub(super) use poise_math::fill_over as fill;

/// The line just outside a ring, in the tone the ring is not: it keeps the ring visible on every
/// wallpaper. Light below the luminance where black and white contrast equally.
pub(super) fn outside_line(ring: LinearRgba) -> Paint {
    if luminance(ring) < 0.18 {
        (LinearRgba::WHITE, 0.60)
    } else {
        (LinearRgba::BLACK, 0.45)
    }
}

pub(super) fn paint((color, opacity): Line) -> Paint {
    (color.to_linear(), opacity)
}
