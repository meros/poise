//! How the parts look that Poise draws itself, beside the windows: pins, notices, labels, tags.
//!
//! A look has a style of its own for every [`StyledPart`]. A config, or a panel with `poise_style`,
//! sets some properties over it for a [selector](SELECTORS): all parts, a class of them, or one.
//! What a part says, where it stands and how it moves is not a style.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use poise_math::Srgba;
use serde::{Deserialize, Serialize};

use crate::glass::{LayerEffects, parse_hex_rgba};
use crate::text::{FontFamily, TextFont};

/// What a style can be set for: a class, or one part of it after a dot. `*` is all that have a
/// surface of their own; a `key`, a `button` and the tab that shows stand on one of those and follow it.
pub const SELECTORS: [&str; 21] = [
    "*",
    "card",
    "card.pin",
    "card.notice",
    "card.welcome",
    "card.request",
    "label",
    "label.overview",
    "label.switcher",
    "label.search",
    "tag",
    "tag.resize",
    "tag.share",
    "tag.agent",
    "title",
    "title.current",
    "title.focused",
    "key",
    "key.current",
    "button",
    "button.hover",
];

/// One part with a style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum StyledPart {
    /// A pin (`docs/PINS.md`).
    Pin,
    /// The errors of the config.
    Notice,
    /// The first keys, for somebody without a config.
    Welcome,
    /// What an agent asks for.
    Request,
    OverviewLabel,
    SwitcherLabel,
    /// The search field of the overview.
    Search,
    /// The size, while a window is resized.
    ResizeTag,
    /// The shares, while an edge between tiles is held.
    ShareTag,
    AgentTag,
    /// The titles of tabs and in title bars: their text, their colour for what is wrong, and their
    /// glass. The rest of them is `font`, `titlebar_padding` and `client.*`.
    Title,
    /// The tab of a group that shows, on the titles: its text and its fill. `focused`: the group
    /// has the focus.
    CurrentTitle {
        focused: bool,
    },
    /// The key in a label. `current`: of the workspace the user came from.
    OverviewKey {
        current: bool,
    },
    SwitcherKey {
        current: bool,
    },
    /// A button on a pin. `hover`: the pointer is on it.
    PinButton {
        hover: bool,
    },
}

impl StyledPart {
    pub const ALL: [Self; 19] = [
        Self::Pin,
        Self::Notice,
        Self::Welcome,
        Self::Request,
        Self::OverviewLabel,
        Self::SwitcherLabel,
        Self::Search,
        Self::ResizeTag,
        Self::ShareTag,
        Self::AgentTag,
        Self::Title,
        Self::CurrentTitle { focused: false },
        Self::CurrentTitle { focused: true },
        Self::OverviewKey { current: false },
        Self::OverviewKey { current: true },
        Self::SwitcherKey { current: false },
        Self::SwitcherKey { current: true },
        Self::PinButton { hover: false },
        Self::PinButton { hover: true },
    ];

    /// The selectors that count for it; a later one wins.
    #[must_use]
    pub const fn selectors(self) -> &'static [&'static str] {
        match self {
            Self::Pin => &["*", "card", "card.pin"],
            Self::Notice => &["*", "card", "card.notice"],
            Self::Welcome => &["*", "card", "card.welcome"],
            Self::Request => &["*", "card", "card.request"],
            Self::OverviewLabel => &["*", "label", "label.overview"],
            Self::SwitcherLabel => &["*", "label", "label.switcher"],
            Self::Search => &["*", "label", "label.search"],
            Self::ResizeTag => &["*", "tag", "tag.resize"],
            Self::ShareTag => &["*", "tag", "tag.share"],
            Self::AgentTag => &["*", "tag", "tag.agent"],
            Self::Title => &["*", "title"],
            Self::CurrentTitle { focused: false } => &["title.current"],
            Self::CurrentTitle { focused: true } => &["title.current", "title.focused"],
            Self::OverviewKey { current: false } | Self::SwitcherKey { current: false } => &["key"],
            Self::OverviewKey { current: true } | Self::SwitcherKey { current: true } => {
                &["key", "key.current"]
            }
            Self::PinButton { hover: false } => &["button"],
            Self::PinButton { hover: true } => &["button", "button.hover"],
        }
    }

    /// The part it stands on.
    #[must_use]
    pub const fn stands_on(self) -> Option<Self> {
        match self {
            Self::CurrentTitle { .. } => Some(Self::Title),
            Self::OverviewKey { .. } => Some(Self::OverviewLabel),
            Self::SwitcherKey { .. } => Some(Self::SwitcherLabel),
            Self::PinButton { .. } => Some(Self::Pin),
            _ => None,
        }
    }
}

/// What the surface of a part is made of.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Material {
    /// Its fill alone.
    #[default]
    Plain,
    /// The glass that the look gives to titles.
    Titles,
    /// The glass that `layer_effects` sets for this name; its fill alone while there is none.
    Named(Arc<str>),
}

/// The whole style of one part. Colours are sRGB with an alpha.
#[derive(Debug, Clone, PartialEq)]
pub struct PartStyle {
    /// Text that matters, and other text.
    pub text: Srgba,
    pub text_soft: Srgba,
    pub fill: Srgba,
    /// `fill` was asked for. Glass has a tint of its own otherwise.
    pub tinted: bool,
    pub line: Srgba,
    pub line_width: f32,
    /// What is wrong, and what waits for an answer.
    pub danger: Srgba,
    pub warning: Srgba,
    pub radius: f32,
    /// Between the edge and what is in it.
    pub padding: f32,
    pub shadow: bool,
    pub material: Material,
    /// Without a weight: that of each text is [`Self::weight`] or [`Self::strong`].
    pub font: TextFont,
    pub font_size: f32,
    pub weight: Option<u16>,
    pub strong: u16,
}

impl PartStyle {
    /// The font of other text.
    #[must_use]
    pub fn plain_font(&self) -> TextFont {
        TextFont {
            weight: self.weight,
            ..self.font.clone()
        }
    }

    /// The font of names and titles.
    #[must_use]
    pub fn strong_font(&self) -> TextFont {
        self.font.clone().with_weight(self.strong)
    }

    /// The radius of what stands `inset` inside of the edge, so that both corners have one middle.
    #[must_use]
    pub fn inner_radius(&self, inset: f32) -> f32 {
        (self.radius - inset).max(0.0)
    }

    /// Its glass, for a surface that is `short` at its smallest, when its material is one that
    /// `effects` name.
    #[must_use]
    pub fn glass(
        &self,
        effects: &BTreeMap<String, LayerEffects>,
        short: f32,
    ) -> Option<LayerEffects> {
        let Material::Named(name) = &self.material else {
            return None;
        };
        let glass = effects
            .get(name.as_ref())
            .filter(|fx| fx.has_backdrop_effect())?;
        Some(self.tint(glass.clone(), short))
    }

    /// `glass` with the fill of this style, if it asks for one.
    #[must_use]
    pub fn tint(&self, mut glass: LayerEffects, short: f32) -> LayerEffects {
        if self.tinted {
            glass.fill_color = hex_of(Srgba {
                a: 1.0,
                ..self.fill
            });
            glass.fill_alpha = self.fill.a;
        }
        glass.bezel = glass.bezel.min((short * 0.5 - 1.0).max(1.0));
        glass
    }

    /// On the way from `a` to `b`: the colours, and at once all else.
    #[must_use]
    pub fn mix(a: &Self, b: &Self, t: f32) -> Self {
        if t >= 1.0 {
            return b.clone();
        }
        let color = |a: Srgba, b: Srgba| {
            // One that is not seen has no colour to come from or to go to.
            let (a, b) = match (a.a > 0.0, b.a > 0.0) {
                (false, true) => (Srgba { a: 0.0, ..b }, b),
                (true, false) => (a, Srgba { a: 0.0, ..a }),
                _ => (a, b),
            };
            let part = |a: f32, b: f32| a + (b - a) * t;
            Srgba::new(
                part(a.r, b.r),
                part(a.g, b.g),
                part(a.b, b.b),
                part(a.a, b.a),
            )
        };
        Self {
            text: color(a.text, b.text),
            text_soft: color(a.text_soft, b.text_soft),
            fill: color(a.fill, b.fill),
            line: color(a.line, b.line),
            danger: color(a.danger, b.danger),
            warning: color(a.warning, b.warning),
            ..b.clone()
        }
    }
}

/// Some properties of a style, set over those of the look.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StylePatch {
    text: Option<Srgba>,
    text_soft: Option<Srgba>,
    fill: Option<Srgba>,
    /// `None` in it: no line.
    line: Option<Option<(Srgba, f32)>>,
    danger: Option<Srgba>,
    warning: Option<Srgba>,
    radius: Option<f32>,
    padding: Option<f32>,
    shadow: Option<bool>,
    /// `None` in it: no glass.
    material: Option<Option<Arc<str>>>,
    font: Option<Arc<str>>,
    font_size: Option<f32>,
    weight: Option<u16>,
    strong: Option<u16>,
}

/// The properties that `poise_style` knows, and what each takes.
pub const PROPERTIES: [(&str, &str); 13] = [
    ("text", COLOR),
    ("text_soft", COLOR),
    ("fill", COLOR),
    (
        "line",
        "must be `none`, or a #rrggbb or #rrggbbaa colour and a width from 0 to 8",
    ),
    ("danger", COLOR),
    ("warning", COLOR),
    ("radius", "must be 0 to 999"),
    ("padding", "must be 0 to 64"),
    ("shadow", "must be on or off"),
    ("material", "must be a name of layer_effects, or `none`"),
    ("font", "must be the name of a font family"),
    ("font_size", "must be 6 to 64"),
    (
        "font_weight",
        "must be one or two whole numbers from 100 to 900",
    ),
];
const COLOR: &str = "must be a #rrggbb or #rrggbbaa colour";

impl StylePatch {
    /// Take over `<property> <value>; <property> <value>`. Returns the first property that nobody
    /// has: it is skipped, and the rest counts.
    ///
    /// # Errors
    ///
    /// A value that its property does not take. Nothing is taken over then.
    pub fn apply(&mut self, items: &str) -> Result<Option<String>, String> {
        let mut next = self.clone();
        let mut unknown = None;
        for item in items.split(';').map(str::trim).filter(|i| !i.is_empty()) {
            let (name, value) = item.split_once(char::is_whitespace).unwrap_or((item, ""));
            let value = value.trim();
            let Some((_, expects)) = PROPERTIES.iter().find(|(known, _)| *known == name) else {
                unknown.get_or_insert_with(|| name.to_string());
                continue;
            };
            next.put(name, value)
                .ok_or_else(|| format!("{name} {expects}, not `{value}`"))?;
        }
        *self = next;
        Ok(unknown)
    }

    fn put(&mut self, name: &str, value: &str) -> Option<()> {
        let color = || Some(Some(parse_hex_rgba(value)?));
        let number = |most: f32| Some(Some(number(value, 0.0, most)?));
        match name {
            "text" => self.text = color()?,
            "text_soft" => self.text_soft = color()?,
            "fill" => self.fill = color()?,
            "danger" => self.danger = color()?,
            "warning" => self.warning = color()?,
            "line" if value == "none" => self.line = Some(None),
            "line" => {
                let mut words = value.split_whitespace();
                let color = parse_hex_rgba(words.next()?)?;
                let width = words
                    .next()
                    .map_or(Some(1.0), |w| self::number(w, 0.0, 8.0))?;
                if words.next().is_some() {
                    return None;
                }
                self.line = Some(Some((color, width)));
            }
            "radius" => self.radius = number(999.0)?,
            "padding" => self.padding = number(64.0)?,
            "shadow" => {
                self.shadow = Some(match value {
                    "on" => true,
                    "off" => false,
                    _ => return None,
                });
            }
            "material" if value == "none" => self.material = Some(None),
            "material" if !value.is_empty() => self.material = Some(Some(value.into())),
            "font" if !value.is_empty() => self.font = Some(value.into()),
            "font_size" => self.font_size = Some(self::number(value, 6.0, 64.0)?),
            "font_weight" => {
                let read = |w: &str| w.parse().ok().filter(|w| (100..=900).contains(w));
                let mut words = value.split_whitespace();
                let plain = read(words.next()?)?;
                let strong = words.next().map(read);
                if words.next().is_some() || strong == Some(None) {
                    return None;
                }
                self.weight = Some(plain);
                self.strong = strong.flatten().or(self.strong);
            }
            _ => return None,
        }
        Some(())
    }

    /// Set what this names in `style`.
    fn over(&self, style: &mut PartStyle, configured: Option<&FontFamily>) {
        fn set<T: Copy>(to: &mut T, from: Option<T>) {
            if let Some(from) = from {
                *to = from;
            }
        }
        set(&mut style.text, self.text);
        set(&mut style.fill, self.fill);
        style.tinted |= self.fill.is_some();
        // Text that has to be read on a fill nobody chose it for.
        if let (Some(fill), None) = (self.fill, self.text)
            && fill.a > 0.5
            && contrast(style.text, fill) < 3.0
        {
            style.text = readable_on(fill);
            style.text_soft = Srgba {
                a: 0.8,
                ..style.text
            };
        }
        // Softer than a text that is new.
        if let (Some(text), None) = (self.text, self.text_soft) {
            style.text_soft = Srgba {
                a: text.a * 0.8,
                ..text
            };
        }
        set(&mut style.text_soft, self.text_soft);
        match self.line {
            Some(Some((color, width))) => (style.line, style.line_width) = (color, width),
            Some(None) => style.line_width = 0.0,
            None => {}
        }
        set(&mut style.danger, self.danger);
        set(&mut style.warning, self.warning);
        set(&mut style.radius, self.radius);
        set(&mut style.padding, self.padding);
        set(&mut style.shadow, self.shadow);
        if let Some(material) = &self.material {
            style.material = material.clone().map_or(Material::Plain, Material::Named);
        }
        if let Some(font) = &self.font {
            style.font.family = family(font);
        }
        if let Some(size) = self.font_size {
            style.font_size = size;
            // The size of the configured font wins over that of a label in it.
            if style.font.family == FontFamily::Configured {
                style.font.family = configured.cloned().unwrap_or(FontFamily::SansSerif);
            }
        }
        if self.weight.is_some() {
            style.weight = self.weight;
        }
        set(&mut style.strong, self.strong);
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// This with what `later` names over it.
    fn with(&mut self, later: &Self) {
        // Every value that is written is one that is read.
        let _ = self.apply(&later.to_string());
    }
}

impl std::fmt::Display for StylePatch {
    /// As `poise_style` takes it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = String::new();
        let mut put = |name: &str, value: Option<String>| {
            if let Some(value) = value {
                let sep = if out.is_empty() { "" } else { "; " };
                let _ = write!(out, "{sep}{name} {value}");
            }
        };
        put("text", self.text.map(hex_of));
        put("text_soft", self.text_soft.map(hex_of));
        put("fill", self.fill.map(hex_of));
        let line = |line: Option<(Srgba, f32)>| {
            line.map_or("none".into(), |(c, w)| format!("{} {w}", hex_of(c)))
        };
        put("line", self.line.map(line));
        put("danger", self.danger.map(hex_of));
        put("warning", self.warning.map(hex_of));
        put("radius", self.radius.map(|v| v.to_string()));
        put("padding", self.padding.map(|v| v.to_string()));
        let on = |on| if on { "on" } else { "off" }.to_string();
        put("shadow", self.shadow.map(on));
        let material = self.material.as_ref();
        put(
            "material",
            material.map(|m| m.as_deref().unwrap_or("none").to_string()),
        );
        put("font", self.font.as_deref().map(str::to_string));
        put("font_size", self.font_size.map(|v| v.to_string()));
        let weight = |plain: u16| match self.strong {
            Some(strong) => format!("{plain} {strong}"),
            None => plain.to_string(),
        };
        put("font_weight", self.weight.map(weight));
        f.write_str(&out)
    }
}

/// The styles that a config or commands set, by selector. Written as a table of what
/// `poise_style` takes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(
    try_from = "BTreeMap<String, String>",
    into = "BTreeMap<String, String>"
)]
pub struct PartStyles(BTreeMap<String, StylePatch>);

impl PartStyles {
    /// `poise_style <selector> <items>`. Returns the first name that nobody has, which is skipped.
    ///
    /// # Errors
    ///
    /// A value that its property does not take. Nothing changes then.
    pub fn apply(&mut self, selector: &str, items: &str) -> Result<Option<String>, String> {
        let known = SELECTORS.contains(&selector);
        let mut patch = self.0.get(selector).cloned().unwrap_or_default();
        let unknown = patch.apply(items)?;
        if !known {
            return Ok(Some(selector.to_string()));
        }
        if !patch.is_empty() {
            self.0.insert(selector.to_string(), patch);
        }
        Ok(unknown)
    }

    /// Set `later` over these.
    pub fn extend(&mut self, later: &Self) {
        for (selector, patch) in &later.0 {
            self.0.entry(selector.clone()).or_default().with(patch);
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `own`, the style of the look for `part`, with what is set for it. `configured`: the family
    /// of the configured font.
    #[must_use]
    pub fn resolve(
        &self,
        part: StyledPart,
        mut own: PartStyle,
        configured: Option<&FontFamily>,
    ) -> PartStyle {
        for selector in part.selectors() {
            if let Some(patch) = self.0.get(*selector) {
                patch.over(&mut own, configured);
            }
        }
        own
    }
}

impl TryFrom<BTreeMap<String, String>> for PartStyles {
    type Error = String;

    fn try_from(lines: BTreeMap<String, String>) -> Result<Self, String> {
        let mut out = Self::default();
        for (selector, items) in lines {
            if let Some(unknown) = out.apply(&selector, &items)? {
                tracing::warn!("poise_style {selector}: `{unknown}` is not known, skipped");
            }
        }
        Ok(out)
    }
}

impl From<PartStyles> for BTreeMap<String, String> {
    fn from(styles: PartStyles) -> Self {
        let lines = styles.0.into_iter();
        lines.map(|(s, patch)| (s, patch.to_string())).collect()
    }
}

/// The family with this name; `monospace` and `sans-serif` are whatever the system has.
#[must_use]
pub fn family(name: &str) -> FontFamily {
    match name.to_ascii_lowercase().as_str() {
        "monospace" | "mono" => FontFamily::Monospace,
        "sans" | "sans-serif" => FontFamily::SansSerif,
        _ => FontFamily::Named(name.into()),
    }
}

fn number(word: &str, least: f32, most: f32) -> Option<f32> {
    let value: f32 = word.parse().ok()?;
    (least..=most).contains(&value).then_some(value)
}

fn hex_of(c: Srgba) -> String {
    let [r, g, b, a] = [c.r, c.g, c.b, c.a].map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8);
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

fn luminance(c: Srgba) -> f32 {
    let c = c.to_linear();
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

/// As WCAG has it, 1 to 21.
fn contrast(a: Srgba, b: Srgba) -> f32 {
    let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
    a.max(b) / a.min(b)
}

fn readable_on(fill: Srgba) -> Srgba {
    let (black, white) = (
        Srgba::new(0.0, 0.0, 0.0, 1.0),
        Srgba::new(1.0, 1.0, 1.0, 1.0),
    );
    if contrast(black, fill) > contrast(white, fill) {
        black
    } else {
        white
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(hex: &str) -> Srgba {
        parse_hex_rgba(hex).expect("a colour")
    }

    fn own() -> PartStyle {
        PartStyle {
            text: rgb("#eeeeee"),
            text_soft: rgb("#cccccc"),
            fill: rgb("#222222"),
            tinted: false,
            line: rgb("#eeeeee40"),
            line_width: 1.0,
            danger: rgb("#ff0000"),
            warning: rgb("#ffff00"),
            radius: 10.0,
            padding: 8.0,
            shadow: true,
            material: Material::Plain,
            font: TextFont::default(),
            font_size: 13.0,
            weight: None,
            strong: 700,
        }
    }

    fn styles(lines: &[(&str, &str)]) -> PartStyles {
        let mut out = PartStyles::default();
        for (selector, items) in lines {
            assert_eq!(out.apply(selector, items), Ok(None), "{selector} {items}");
        }
        out
    }

    /// The order of the commands does not count, but how closely a selector fits.
    #[test]
    fn the_closest_selector_wins() {
        let set = styles(&[
            ("card.pin", "radius 3"),
            ("card", "radius 2; padding 5"),
            ("*", "radius 1; padding 1; shadow off"),
        ]);
        let pin = set.resolve(StyledPart::Pin, own(), None);
        assert_eq!((pin.radius, pin.padding, pin.shadow), (3.0, 5.0, false));
        let label = set.resolve(StyledPart::OverviewLabel, own(), None);
        assert_eq!((label.radius, label.padding), (1.0, 1.0));
        let key = set.resolve(StyledPart::OverviewKey { current: true }, own(), None);
        assert_eq!(key, own());
        assert!(StyledPart::ALL.iter().all(|p| {
            let known = |s: &&str| SELECTORS.contains(s);
            p.selectors().iter().all(known)
        }));
        let used = |s: &&str| StyledPart::ALL.iter().any(|p| p.selectors().contains(s));
        assert!(SELECTORS.iter().all(used));
    }

    #[test]
    fn a_wrong_value_changes_nothing_and_an_unknown_name_is_skipped() {
        let mut set = styles(&[("card", "radius 4")]);
        let before = set.clone();
        for bad in [
            "radius 9; text red",
            "radius",
            "radius -1",
            "padding 65",
            "line #ffffff 9",
            "line #ffffff 1 1",
            "shadow maybe",
            "font",
            "material",
            "font_size 5",
            "font_weight 50",
            "font_weight 400 bold",
            "radius nan",
        ] {
            assert!(set.apply("card", bad).is_err(), "{bad}");
            assert_eq!(set, before, "{bad}");
        }
        assert_eq!(
            set.apply("card", "glow 3; radius 5"),
            Ok(Some("glow".into()))
        );
        assert_eq!(set.resolve(StyledPart::Pin, own(), None).radius, 5.0);
        assert_eq!(
            set.apply("card.new", "radius 6"),
            Ok(Some("card.new".into()))
        );
        // Also there a value has to be one.
        assert!(set.apply("card.new", "radius x").is_err());
    }

    #[test]
    fn what_is_written_is_read_again() {
        let all = "text #102030; text_soft #10203040; fill #ffffff; line #ffffff80 1.5; \
                   danger #ff0000; warning #00ff00; radius 33; padding 13; shadow off; \
                   material posture-pin; font Ubuntu Sans; font_size 13; font_weight 400 600";
        let set = styles(&[("card", all), ("tag", "line none; material none")]);
        let lines: BTreeMap<String, String> = set.clone().into();
        assert_eq!(lines["card"], all);
        assert_eq!(PartStyles::try_from(lines), Ok(set.clone()));
        let mut over = styles(&[("card", "radius 1; line none")]);
        over.extend(&set);
        assert_eq!(over, set);
    }

    #[test]
    fn a_fill_alone_keeps_its_text_readable() {
        let of = |items| styles(&[("card", items)]).resolve(StyledPart::Pin, own(), None);
        assert_eq!(of("fill #ffffff").text, rgb("#000000"));
        assert_eq!(of("fill #000000").text, own().text);
        // Who sets both gets both.
        let both = of("fill #ffffff; text #eeeeee");
        assert_eq!(both.text, rgb("#eeeeee"));
        assert_eq!(both.text_soft.a, 0.8);
    }

    #[test]
    fn a_size_counts_without_a_font_of_its_own() {
        let set = styles(&[("card", "font_size 15")]);
        let mono = FontFamily::Monospace;
        let style = set.resolve(StyledPart::Pin, own(), Some(&mono));
        assert_eq!((style.font.family, style.font_size), (mono, 15.0));
    }

    #[test]
    fn glass_has_the_tint_that_is_asked_for() {
        let glass = LayerEffects {
            liquid_glass: true,
            fill_color: "#010203".into(),
            fill_alpha: 0.3,
            bezel: 50.0,
            ..LayerEffects::default()
        };
        let effects = BTreeMap::from([("dock".to_string(), glass)]);
        let of = |items| styles(&[("card", items)]).resolve(StyledPart::Pin, own(), None);
        let plain = of("material dock").glass(&effects, 40.0).expect("glass");
        assert_eq!((plain.fill_color.as_str(), plain.bezel), ("#010203", 19.0));
        let tinted = of("material dock; fill #ffffff80").glass(&effects, 40.0);
        assert_eq!(tinted.expect("glass").fill_color, "#ffffff");
        assert!(of("material gone").glass(&effects, 40.0).is_none());
        assert!(of("material none").glass(&effects, 40.0).is_none());
    }
}
