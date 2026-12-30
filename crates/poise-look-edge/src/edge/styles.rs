//! The styles of the parts beside the windows: the look's own, those that `poise_style` sets over
//! them, and the way from one to the next.

use std::collections::BTreeMap;

use poise_math::Srgba;
use poise_scene::FontFamily;
use poise_types::part_style::family;
use poise_types::{Material, PartStyle, PartStyles, StyledPart, TextFont};

use super::fade::{STANDARD, curve};
use super::palette::Tone;
use super::strips::PILL_PAD;
use super::{PALETTE_MS, PILL_RADIUS, STRIP_INSET, text_px};
use crate::reconciler::ReconcilerConfig;

/// What a label stands on lets a little of the picture through.
const LABEL_FILL: f32 = 0.85;

/// What the styles follow from.
#[derive(Debug, Clone, PartialEq)]
struct From {
    tone: Tone,
    parts: PartStyles,
    text_px: f32,
    /// Beside a title.
    title_pad: f32,
    configured: Option<FontFamily>,
}

impl From {
    fn of(config: &ReconcilerConfig) -> Self {
        let families = config.font.as_ref().map(|f| f.families.as_slice());
        Self {
            tone: Tone::of(config),
            parts: config.parts.clone(),
            text_px: text_px(config),
            title_pad: match &config.titles {
                Some(titles) if config.edge.title_padding => {
                    (titles.padding_h - STRIP_INSET).max(4.0)
                }
                _ => PILL_PAD,
            },
            configured: families.and_then(<[_]>::first).map(|name| family(name)),
        }
    }

    fn style(&self, part: StyledPart) -> PartStyle {
        let own = match part.stands_on() {
            Some(below) => on_other(part, &self.style(below), &self.tone),
            None => self.own(part),
        };
        self.parts.resolve(part, own, self.configured.as_ref())
    }

    /// The look's own style of a part with a surface.
    fn own(&self, part: StyledPart) -> PartStyle {
        let tone = &self.tone;
        let with = |(color, a): (Srgba, f32)| Srgba { a, ..color };
        let card = PartStyle {
            text: tone.ink,
            text_soft: tone.ink_soft,
            fill: tone.glass,
            tinted: false,
            line: with((tone.ink, tone.card_line)),
            line_width: 1.0,
            danger: tone.danger,
            warning: tone.warn,
            radius: 10.0,
            padding: 14.0,
            shadow: false,
            material: Material::Plain,
            font: TextFont::default(),
            font_size: self.text_px,
            weight: None,
            strong: 700,
        };
        let label = PartStyle {
            fill: with((tone.glass, LABEL_FILL)),
            line_width: 0.0,
            padding: 4.0,
            weight: Some(500),
            strong: 600,
            ..card.clone()
        };
        match part {
            StyledPart::Notice => PartStyle {
                line: tone.danger,
                ..card
            },
            StyledPart::Welcome => PartStyle {
                line: tone.ink_soft,
                ..card
            },
            StyledPart::Request => PartStyle {
                line: tone.warn,
                line_width: 2.0,
                ..card
            },
            StyledPart::OverviewLabel | StyledPart::SwitcherLabel => label,
            StyledPart::Search => PartStyle {
                line: with((tone.ink, 0.45)),
                line_width: 1.0,
                radius: 6.0,
                padding: 10.0,
                ..label
            },
            StyledPart::ResizeTag | StyledPart::ShareTag | StyledPart::AgentTag => PartStyle {
                line: with(tone.glass_rim),
                radius: 999.0,
                padding: 13.0,
                material: Material::Titles,
                weight: Some(500),
                strong: 500,
                ..card
            },
            StyledPart::Title => PartStyle {
                line: with(tone.glass_rim),
                radius: PILL_RADIUS + STRIP_INSET,
                padding: self.title_pad,
                material: Material::Titles,
                weight: Some(400),
                strong: 600,
                ..card
            },
            StyledPart::Pin
            | StyledPart::CurrentTitle { .. }
            | StyledPart::OverviewKey { .. }
            | StyledPart::SwitcherKey { .. }
            | StyledPart::PinButton { .. } => PartStyle {
                padding: 8.0,
                shadow: true,
                ..card
            },
        }
    }
}

/// The look's own style of a part that stands on `below`, whose colours and font it has.
fn on_other(part: StyledPart, below: &PartStyle, tone: &Tone) -> PartStyle {
    let ink = |a: f32| Srgba { a, ..below.text };
    let on = PartStyle {
        shadow: false,
        material: Material::Plain,
        tinted: false,
        line_width: 0.0,
        ..below.clone()
    };
    match part {
        StyledPart::CurrentTitle { .. } => PartStyle {
            fill: ink(tone.active),
            radius: below.inner_radius(STRIP_INSET),
            ..on
        },
        StyledPart::PinButton { hover } => PartStyle {
            fill: ink(if hover { tone.pressed } else { tone.button }),
            radius: below.radius.min(6.0),
            padding: 8.0,
            ..on
        },
        StyledPart::OverviewKey { current } | StyledPart::SwitcherKey { current } => PartStyle {
            text: if current {
                Srgba {
                    a: 1.0,
                    ..below.fill
                }
            } else {
                below.text
            },
            fill: ink(if current { 1.0 } else { 0.0 }),
            line: ink(0.45),
            line_width: 1.0,
            radius: below.inner_radius(below.padding),
            ..on
        },
        _ => on,
    }
}

/// The styles of all parts, on their way to those of the config.
#[derive(Debug, Clone)]
pub(super) struct Styles {
    from: From,
    before: BTreeMap<StyledPart, PartStyle>,
    to: BTreeMap<StyledPart, PartStyle>,
    now: BTreeMap<StyledPart, PartStyle>,
    since: u64,
    fades: bool,
}

impl Styles {
    fn at(from: From) -> Self {
        let all = all(&from);
        Self {
            from,
            before: BTreeMap::new(),
            to: all.clone(),
            now: all,
            since: 0,
            fades: false,
        }
    }

    /// Head for the styles of `config`. They leave with the palette, and arrive with it.
    pub(super) fn begin(of: &mut Option<Self>, config: &ReconcilerConfig, now_ms: u64) {
        let from = From::of(config);
        let Some(styles) = of else {
            *of = Some(Self::at(from));
            return;
        };
        if styles.from != from {
            styles.to = all(&from);
            styles.from = from;
            styles.before = std::mem::take(&mut styles.now);
            styles.since = now_ms;
            styles.fades = true;
        } else if !styles.fades {
            return;
        }
        let t = if config.animate_layout {
            now_ms.saturating_sub(styles.since) as f32 / PALETTE_MS
        } else {
            1.0
        };
        styles.fades = t < 1.0;
        let t = curve(STANDARD, t);
        styles.now = (styles.to.iter())
            .map(|(part, to)| (*part, PartStyle::mix(&styles.before[part], to, t)))
            .collect();
    }

    pub(super) const fn fades(&self) -> bool {
        self.fades
    }

    /// The style of `part` to draw with, when the look has not drawn yet that of `config`.
    pub(super) fn of(
        styles: Option<&Self>,
        part: StyledPart,
        config: &ReconcilerConfig,
    ) -> PartStyle {
        styles.map_or_else(|| From::of(config).style(part), |s| s.now[&part].clone())
    }
}

fn all(from: &From) -> BTreeMap<StyledPart, PartStyle> {
    let parts = StyledPart::ALL.into_iter();
    parts.map(|part| (part, from.style(part))).collect()
}
