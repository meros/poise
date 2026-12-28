//! The settings that a config line and a command both set: their names, values and ranges.
//!
//! One line of a sway config, one key of a TOML config and one command at run time all go through
//! [`Setting::parse`], so that they know the same names and refuse the same values with the same
//! words. A setting is written and stored as the line that sets it ([`Setting`]'s `Display`).

use std::fmt;

use poise_math::Srgba;
use serde::{Deserialize, Serialize};

use crate::{FontDescription, TitleAlign, parse_hex_rgba};

/// A value that a setting does not take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadValue {
    /// The setting without its value.
    pub name: String,
    /// The setting as it was written.
    pub written: String,
    /// What it takes: "must be 0 to 99".
    pub expects: String,
}

impl fmt::Display for BadValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.written, self.expects)
    }
}

impl std::error::Error for BadValue {}

/// Enums whose values are words in a config.
macro_rules! words {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident = $word:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum $name { $($(#[$vdoc])* $variant),+ }

        impl $name {
            #[must_use]
            pub fn parse(word: &str) -> Option<Self> {
                match word { $($word => Some(Self::$variant),)+ _ => None }
            }

            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $word),+ }
            }
        }
    };
}

words! {
    /// Whether the lines around windows are made for a light or a dark desktop.
    Tone {
        /// As light as `client.unfocused` is.
        #[default]
        Auto = "auto",
        Light = "light",
        Dark = "dark",
    }
}
words! {
    /// Which windows have a shadow.
    ShadowsUnder {
        /// Floating windows, and what is lifted.
        #[default]
        Loose = "loose",
        All = "all",
    }
}
words! {
    /// What the titles of a tabbed or stacked container are made of.
    TabStyle {
        #[default]
        Glass = "glass",
        /// The title colours of `client.*`.
        Solid = "solid",
    }
}

words! {
    /// The corner of the screen that pins stack from.
    PinCorner {
        #[serde(rename = "top_left")]
        TopLeft = "top_left",
        #[serde(rename = "top_right")]
        TopRight = "top_right",
        #[serde(rename = "bottom_left")]
        BottomLeft = "bottom_left",
        #[default]
        #[serde(rename = "bottom_right")]
        BottomRight = "bottom_right",
    }
}

impl PinCorner {
    #[must_use]
    pub const fn is_left(self) -> bool {
        matches!(self, Self::TopLeft | Self::BottomLeft)
    }

    #[must_use]
    pub const fn is_top(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopRight)
    }
}

words! {
    /// The largest picture of a pin.
    PinSize {
        Small = "small",
        #[default]
        Medium = "medium",
        Large = "large",
    }
}

impl PinSize {
    /// Width and height in logical pixels.
    #[must_use]
    pub const fn limits(self) -> [f32; 2] {
        match self {
            Self::Small => [320.0, 200.0],
            Self::Medium => [400.0, 250.0],
            Self::Large => [520.0, 325.0],
        }
    }
}

/// A value in a TOML config: a number, or a word.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Written {
    Number(f32),
    Word(String),
}

impl Written {
    fn text(&self) -> String {
        match self {
            Self::Number(n) => n.to_string(),
            Self::Word(w) => w.clone(),
        }
    }
}

/// How long the ring shows where the next window opens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Written", into = "Written")]
pub enum NextWindow {
    Off,
    /// Milliseconds after it was asked for.
    For(f32),
    Always,
}

impl NextWindow {
    const EXPECTS: &str = "must be off, always, or 200 to 10000 ms";

    fn parse(word: &str) -> Option<Self> {
        match word {
            "off" => Some(Self::Off),
            "always" => Some(Self::Always),
            _ => number(word, 200.0, 10_000.0).map(Self::For),
        }
    }
}

impl Default for NextWindow {
    fn default() -> Self {
        Self::For(1400.0)
    }
}

impl fmt::Display for NextWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => f.write_str("off"),
            Self::For(ms) => write!(f, "{ms}"),
            Self::Always => f.write_str("always"),
        }
    }
}

impl TryFrom<Written> for NextWindow {
    type Error = &'static str;

    fn try_from(value: Written) -> Result<Self, Self::Error> {
        Self::parse(&value.text()).ok_or(Self::EXPECTS)
    }
}

impl From<NextWindow> for Written {
    fn from(value: NextWindow) -> Self {
        match value {
            NextWindow::For(ms) => Self::Number(ms),
            word => Self::Word(word.to_string()),
        }
    }
}

/// How long one kind of motion takes, in milliseconds; 0 is `off`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Written", into = "Written")]
pub struct MotionTime(pub f32);

impl MotionTime {
    const EXPECTS: &str = "must be off, or 1 to 5000 ms";

    fn parse(word: &str) -> Option<Self> {
        if word == "off" {
            return Some(Self(0.0));
        }
        number(word, 1.0, 5000.0).map(Self)
    }
}

impl fmt::Display for MotionTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 > 0.0 {
            write!(f, "{}", self.0)
        } else {
            f.write_str("off")
        }
    }
}

impl TryFrom<Written> for MotionTime {
    type Error = &'static str;

    fn try_from(value: Written) -> Result<Self, Self::Error> {
        Self::parse(&value.text()).ok_or(Self::EXPECTS)
    }
}

impl From<MotionTime> for Written {
    fn from(value: MotionTime) -> Self {
        if value.0 > 0.0 {
            Self::Number(value.0)
        } else {
            Self::Word(value.to_string())
        }
    }
}

/// The exponent of the corners: 2 is a circle.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Written", into = "Written")]
pub struct CornerShape(pub f32);

impl CornerShape {
    pub const CIRCLE: Self = Self(2.0);
    pub const SQUIRCLE: Self = Self(3.2);
    const EXPECTS: &str = "must be circle, squircle, or 2 to 10";

    fn parse(word: &str) -> Option<Self> {
        match word {
            "circle" => Some(Self::CIRCLE),
            "squircle" => Some(Self::SQUIRCLE),
            _ => number(word, 2.0, 10.0).map(Self),
        }
    }
}

impl fmt::Display for CornerShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::CIRCLE => f.write_str("circle"),
            Self::SQUIRCLE => f.write_str("squircle"),
            Self(other) => write!(f, "{other}"),
        }
    }
}

impl TryFrom<Written> for CornerShape {
    type Error = &'static str;

    fn try_from(value: Written) -> Result<Self, Self::Error> {
        Self::parse(&value.text()).ok_or(Self::EXPECTS)
    }
}

impl From<CornerShape> for Written {
    fn from(value: CornerShape) -> Self {
        Self::Word(value.to_string())
    }
}

/// `animation <kind> <time>` of the edge look; `None` is what the other settings give.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EdgeAnimation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open: Option<MotionTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub close: Option<MotionTime>,
    #[serde(rename = "move", skip_serializing_if = "Option::is_none")]
    pub moving: Option<MotionTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ring: Option<MotionTime>,
}

impl EdgeAnimation {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// What only the edge look has: `poise_edge { ... }`, or `[appearance.edge]` in TOML
/// (`docs/LOOK_EDGE.md`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EdgeSettings {
    /// A window that is alone has a ring too.
    pub lone_ring: bool,
    pub next_window: NextWindow,
    /// The line outside of the ring, and the lines around windows without one.
    pub lines: bool,
    pub tone: Tone,
    pub shadows_under: ShadowsUnder,
    pub tabs: TabStyle,
    /// In place of `corner_exponent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corner_shape: Option<CornerShape>,
    /// In place of `appearance.open_scale`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_scale: Option<f32>,
    #[serde(skip_serializing_if = "EdgeAnimation::is_default")]
    pub animation: EdgeAnimation,
}

impl Default for EdgeSettings {
    fn default() -> Self {
        Self {
            lone_ring: false,
            next_window: NextWindow::default(),
            lines: true,
            tone: Tone::Auto,
            shadows_under: ShadowsUnder::Loose,
            tabs: TabStyle::Glass,
            corner_shape: None,
            open_scale: None,
            animation: EdgeAnimation::default(),
        }
    }
}

/// What `animation <kind>` is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionKind {
    Open,
    Close,
    Move,
    Ring,
}

impl MotionKind {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "open" => Some(Self::Open),
            "close" => Some(Self::Close),
            "move" => Some(Self::Move),
            "ring" => Some(Self::Ring),
            _ => None,
        }
    }
}

/// One setting with its value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Setting {
    /// `default_border`.
    BorderWidth(f32),
    /// `default_floating_border`.
    FloatingBorder(Border, f32),
    /// Whether a floating window dragged to an edge of the screen takes a part of it.
    FloatingSnap(bool),
    /// No title bar over a tab group with one window.
    HideLoneTab(bool),
    CornerRadius(f32),
    SmartCornerRadius(bool),
    Blur(bool),
    BlurXray(bool),
    BlurPasses(u32),
    BlurRadius(f32),
    BlurNoise(f32),
    BlurBrightness(f32),
    BlurContrast(f32),
    BlurSaturation(f32),
    Shadows(bool),
    ShadowBlurRadius(f32),
    ShadowOffset([f32; 2]),
    ShadowColor(Srgba),
    ShadowInactiveColor(Srgba),
    /// `default_dim_inactive`: how much of the dim colour lies over windows without focus.
    DimInactive(f32),
    DimColor(Srgba),
    DimUrgentColor(Srgba),
    Font(FontDescription),
    TitleAlign(TitleAlign),
    /// Left and right of a title, and above and below it.
    TitlePadding([f32; 2]),
    AnimationDuration(f32),
    ReducedMotion(bool),
    LoneRing(bool),
    NextWindow(NextWindow),
    Lines(bool),
    Tone(Tone),
    CornerShape(CornerShape),
    ShadowsUnder(ShadowsUnder),
    Tabs(TabStyle),
    OpenScale(f32),
    Animation(MotionKind, MotionTime),
    PinSize(PinSize),
    PinCorner(PinCorner),
}

/// `word` as a number from `min` to `max`.
#[must_use]
pub fn number(word: &str, min: f32, max: f32) -> Option<f32> {
    word.parse().ok().filter(|v| (min..=max).contains(v))
}

/// A sway boolean.
#[must_use]
pub fn switch(word: &str) -> Option<bool> {
    match word.to_ascii_lowercase().as_str() {
        "1" | "yes" | "on" | "true" | "enable" | "enabled" | "active" => Some(true),
        "0" | "no" | "off" | "false" | "disable" | "disabled" | "inactive" => Some(false),
        _ => None,
    }
}

const COLOR: &str = "must be a #rrggbb or #rrggbbaa colour";
const SWITCH: &str = "must be on or off";
const BORDER: &str = "must be `none`, or `normal` or `pixel` with 0 to 20";

impl Setting {
    /// The first word of every setting.
    pub const NAMES: [&str; 30] = [
        "default_border",
        "default_floating_border",
        "floating_snap",
        "hide_lone_tab",
        "corner_radius",
        "smart_corner_radius",
        "blur",
        "blur_xray",
        "blur_passes",
        "blur_radius",
        "blur_noise",
        "blur_brightness",
        "blur_contrast",
        "blur_saturation",
        "shadows",
        "shadow_blur_radius",
        "shadow_offset",
        "shadow_color",
        "shadow_inactive_color",
        "default_dim_inactive",
        "dim_inactive_colors.unfocused",
        "dim_inactive_colors.urgent",
        "font",
        "title_align",
        "titlebar_padding",
        "animation_duration_ms",
        "poise_reduced_motion",
        "poise_edge",
        "poise_pin_size",
        "poise_pin_corner",
    ];
    /// What comes after `poise_edge`.
    pub const EDGE_KEYS: [&str; 9] = [
        "lone_ring",
        "next_window",
        "lines",
        "tone",
        "corner_shape",
        "shadows_under",
        "tabs",
        "open_scale",
        "animation",
    ];

    /// The setting that a line with `name` and `args` gives. `None` when no setting has the name.
    ///
    /// # Errors
    ///
    /// The setting does not take that value.
    #[must_use]
    pub fn parse(name: &str, args: &[&str]) -> Option<Result<Self, BadValue>> {
        let result = if name == "poise_edge" {
            match args {
                ["animation", kind, value @ ..] if MotionKind::parse(kind).is_some() => {
                    Self::parse_motion(kind, value)
                }
                [key, value @ ..] => Self::parse_edge(key, value),
                [] => Err("must have a setting, as `poise_edge lines off`".to_string()),
            }
        } else {
            Self::parse_shared(name, args)?
        };
        Some(result.map_err(|expects| BadValue {
            name: match (name, args) {
                ("poise_edge", ["animation", kind, ..]) => format!("{name} animation {kind}"),
                ("poise_edge", [key, ..]) => format!("{name} {key}"),
                _ => name.to_string(),
            },
            written: [&[name], args].concat().join(" "),
            expects,
        }))
    }

    fn parse_motion(kind: &str, value: &[&str]) -> Result<Self, String> {
        match (MotionKind::parse(kind), value) {
            (Some(kind), [word]) => MotionTime::parse(word).map(|t| Self::Animation(kind, t)),
            _ => None,
        }
        .ok_or_else(|| MotionTime::EXPECTS.to_string())
    }

    fn parse_edge(key: &str, value: &[&str]) -> Result<Self, String> {
        // Something that no key takes.
        let word = match value {
            [word] => word,
            _ => "",
        };
        let on_off = |make: fn(bool) -> Self| switch(word).map(make).ok_or(SWITCH);
        match key {
            "lone_ring" => on_off(Self::LoneRing),
            "lines" => on_off(Self::Lines),
            "next_window" => NextWindow::parse(word)
                .map(Self::NextWindow)
                .ok_or(NextWindow::EXPECTS),
            "tone" => Tone::parse(word)
                .map(Self::Tone)
                .ok_or("must be auto, light or dark"),
            "corner_shape" => CornerShape::parse(word)
                .map(Self::CornerShape)
                .ok_or(CornerShape::EXPECTS),
            "shadows_under" => ShadowsUnder::parse(word)
                .map(Self::ShadowsUnder)
                .ok_or("must be loose or all"),
            "tabs" => TabStyle::parse(word)
                .map(Self::Tabs)
                .ok_or("must be glass or solid"),
            "open_scale" => number(word, 0.5, 1.0)
                .map(Self::OpenScale)
                .ok_or("must be 0.5 to 1"),
            "animation" => Err("must be `open`, `close`, `move` or `ring` with a time"),
            _ => Err(
                "is not a setting of the edge look: it has lone_ring, next_window, lines, \
                      tone, corner_shape, shadows_under, tabs, open_scale and animation",
            ),
        }
        .map_err(str::to_string)
    }

    fn parse_shared(name: &str, args: &[&str]) -> Option<Result<Self, String>> {
        let only = match args {
            [word] => word,
            _ => "",
        };
        let on_off = |make: fn(bool) -> Self| switch(only).map(make).ok_or(SWITCH.to_string());
        let color =
            |make: fn(Srgba) -> Self| parse_hex_rgba(only).map(make).ok_or(COLOR.to_string());
        let from_to = |min: f32, max: f32, make: fn(f32) -> Self| {
            number(only, min, max)
                .map(make)
                .ok_or_else(|| format!("must be {min} to {max}"))
        };
        Some(match name {
            "default_border" | "default_floating_border" => {
                let border = args.first().and_then(|word| Border::parse(word));
                let make = |width| match border {
                    Some(border) if name == "default_floating_border" => {
                        Self::FloatingBorder(border, width)
                    }
                    _ => Self::BorderWidth(width),
                };
                border_width(args).map(make).ok_or_else(|| match args {
                    ["pixel" | "normal" | "csd", word] if word.parse::<f32>().is_ok() => {
                        "must be 0 to 20".to_string()
                    }
                    _ => BORDER.to_string(),
                })
            }
            "floating_snap" => on_off(Self::FloatingSnap),
            "hide_lone_tab" => on_off(Self::HideLoneTab),
            "corner_radius" => from_to(0.0, 99.0, Self::CornerRadius),
            "smart_corner_radius" => on_off(Self::SmartCornerRadius),
            "blur" => on_off(Self::Blur),
            "blur_xray" => on_off(Self::BlurXray),
            "blur_passes" => only
                .parse()
                .ok()
                .filter(|n| *n <= 10)
                .map(Self::BlurPasses)
                .ok_or("must be a whole number from 0 to 10".to_string()),
            "blur_radius" => from_to(0.0, 10.0, Self::BlurRadius),
            "blur_noise" => from_to(0.0, 1.0, Self::BlurNoise),
            "blur_brightness" => from_to(0.0, 2.0, Self::BlurBrightness),
            "blur_contrast" => from_to(0.0, 2.0, Self::BlurContrast),
            "blur_saturation" => from_to(0.0, 2.0, Self::BlurSaturation),
            "shadows" => on_off(Self::Shadows),
            "shadow_blur_radius" => from_to(0.0, 99.0, Self::ShadowBlurRadius),
            "shadow_offset" => match args {
                [x, y] => number(x, -99.9, 99.9).zip(number(y, -99.9, 99.9)),
                _ => None,
            }
            .map(|(x, y)| Self::ShadowOffset([x, y]))
            .ok_or("must be two numbers from -99.9 to 99.9".to_string()),
            "shadow_color" => color(Self::ShadowColor),
            "shadow_inactive_color" => color(Self::ShadowInactiveColor),
            "default_dim_inactive" => from_to(0.0, 1.0, Self::DimInactive),
            "dim_inactive_colors.unfocused" => color(Self::DimColor),
            "dim_inactive_colors.urgent" => color(Self::DimUrgentColor),
            "font" => FontDescription::parse(&args.join(" "))
                .map(Self::Font)
                .ok_or("must be a font, as `pango:Sans Medium 10`".to_string()),
            "title_align" => TitleAlign::parse(only)
                .map(Self::TitleAlign)
                .ok_or("must be left, center or right".to_string()),
            "titlebar_padding" => {
                let read = |v: &str| v.parse::<u16>().ok().map(f32::from);
                match args {
                    [both] => read(both).map(|p| [p, p]),
                    [h, v] => read(h).zip(read(v)).map(|(h, v)| [h, v]),
                    _ => None,
                }
                .map(Self::TitlePadding)
                .ok_or(
                    "must be `<horizontal> [<vertical>]` in whole pixels, 0 to 65535".to_string(),
                )
            }
            "animation_duration_ms" => from_to(0.0, 5000.0, Self::AnimationDuration),
            "poise_reduced_motion" => on_off(Self::ReducedMotion),
            "poise_pin_size" => PinSize::parse(only)
                .map(Self::PinSize)
                .ok_or("must be small, medium or large".to_string()),
            "poise_pin_corner" => PinCorner::parse(only)
                .map(Self::PinCorner)
                .ok_or("must be top_left, top_right, bottom_left or bottom_right".to_string()),
            _ => return None,
        })
    }

    /// The setting's name, with the key inside `poise_edge`.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::BorderWidth(_) => "default_border",
            Self::FloatingBorder(..) => "default_floating_border",
            Self::FloatingSnap(_) => "floating_snap",
            Self::HideLoneTab(_) => "hide_lone_tab",
            Self::CornerRadius(_) => "corner_radius",
            Self::SmartCornerRadius(_) => "smart_corner_radius",
            Self::Blur(_) => "blur",
            Self::BlurXray(_) => "blur_xray",
            Self::BlurPasses(_) => "blur_passes",
            Self::BlurRadius(_) => "blur_radius",
            Self::BlurNoise(_) => "blur_noise",
            Self::BlurBrightness(_) => "blur_brightness",
            Self::BlurContrast(_) => "blur_contrast",
            Self::BlurSaturation(_) => "blur_saturation",
            Self::Shadows(_) => "shadows",
            Self::ShadowBlurRadius(_) => "shadow_blur_radius",
            Self::ShadowOffset(_) => "shadow_offset",
            Self::ShadowColor(_) => "shadow_color",
            Self::ShadowInactiveColor(_) => "shadow_inactive_color",
            Self::DimInactive(_) => "default_dim_inactive",
            Self::DimColor(_) => "dim_inactive_colors.unfocused",
            Self::DimUrgentColor(_) => "dim_inactive_colors.urgent",
            Self::Font(_) => "font",
            Self::TitleAlign(_) => "title_align",
            Self::TitlePadding(_) => "titlebar_padding",
            Self::AnimationDuration(_) => "animation_duration_ms",
            Self::ReducedMotion(_) => "poise_reduced_motion",
            Self::LoneRing(_) => "poise_edge lone_ring",
            Self::NextWindow(_) => "poise_edge next_window",
            Self::Lines(_) => "poise_edge lines",
            Self::Tone(_) => "poise_edge tone",
            Self::CornerShape(_) => "poise_edge corner_shape",
            Self::ShadowsUnder(_) => "poise_edge shadows_under",
            Self::Tabs(_) => "poise_edge tabs",
            Self::OpenScale(_) => "poise_edge open_scale",
            Self::Animation(MotionKind::Open, _) => "poise_edge animation open",
            Self::Animation(MotionKind::Close, _) => "poise_edge animation close",
            Self::Animation(MotionKind::Move, _) => "poise_edge animation move",
            Self::Animation(MotionKind::Ring, _) => "poise_edge animation ring",
            Self::PinSize(_) => "poise_pin_size",
            Self::PinCorner(_) => "poise_pin_corner",
        }
    }

    /// The value, as it is written after the name.
    #[must_use]
    pub fn value(&self) -> String {
        let on_off = |on: bool| if on { "on" } else { "off" }.to_string();
        match self {
            Self::BorderWidth(w) => format!("pixel {w}"),
            Self::FloatingBorder(Border::None, _) => Border::None.as_str().to_string(),
            Self::FloatingBorder(border, w) => format!("{} {w}", border.as_str()),
            Self::FloatingSnap(on)
            | Self::HideLoneTab(on)
            | Self::SmartCornerRadius(on)
            | Self::Blur(on)
            | Self::BlurXray(on)
            | Self::Shadows(on)
            | Self::ReducedMotion(on)
            | Self::LoneRing(on)
            | Self::Lines(on) => on_off(*on),
            Self::BlurPasses(n) => n.to_string(),
            Self::CornerRadius(v)
            | Self::BlurRadius(v)
            | Self::BlurNoise(v)
            | Self::BlurBrightness(v)
            | Self::BlurContrast(v)
            | Self::BlurSaturation(v)
            | Self::ShadowBlurRadius(v)
            | Self::DimInactive(v)
            | Self::AnimationDuration(v)
            | Self::OpenScale(v) => v.to_string(),
            Self::ShadowOffset([x, y]) | Self::TitlePadding([x, y]) => format!("{x} {y}"),
            Self::ShadowColor(c)
            | Self::ShadowInactiveColor(c)
            | Self::DimColor(c)
            | Self::DimUrgentColor(c) => hex(*c),
            Self::Font(font) => font.to_pango_string(),
            Self::TitleAlign(align) => match align {
                TitleAlign::Left => "left",
                TitleAlign::Center => "center",
                TitleAlign::Right => "right",
            }
            .to_string(),
            Self::NextWindow(next) => next.to_string(),
            Self::Tone(tone) => tone.as_str().to_string(),
            Self::CornerShape(shape) => shape.to_string(),
            Self::ShadowsUnder(under) => under.as_str().to_string(),
            Self::Tabs(tabs) => tabs.as_str().to_string(),
            Self::Animation(_, time) => time.to_string(),
            Self::PinSize(size) => size.as_str().to_string(),
            Self::PinCorner(corner) => corner.as_str().to_string(),
        }
    }
}

/// What `border`, `default_floating_border` and rules say of the frame of a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Border {
    /// A border, and a title bar where the look has one and the app leaves that to Poise.
    Normal,
    /// A border, and no title bar.
    Pixel,
    None,
}

impl Border {
    /// `csd` is `normal`: the app says itself who draws its title bar.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "normal" | "csd" => Some(Self::Normal),
            "pixel" => Some(Self::Pixel),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Pixel => "pixel",
            Self::None => "none",
        }
    }
}

/// The width that `none`, `normal|pixel|csd [<n>]` ask for. It is sway's 2 when none is given.
#[must_use]
pub fn border_width(args: &[&str]) -> Option<f32> {
    match args {
        ["none"] => Some(0.0),
        ["pixel" | "normal" | "csd"] => Some(2.0),
        ["pixel" | "normal" | "csd", n] => number(n, 0.0, 20.0),
        _ => None,
    }
}

fn hex(color: Srgba) -> String {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let (r, g, b, a) = (byte(color.r), byte(color.g), byte(color.b), byte(color.a));
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

impl fmt::Display for Setting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.name(), self.value())
    }
}

impl From<Setting> for String {
    fn from(setting: Setting) -> Self {
        setting.to_string()
    }
}

impl TryFrom<String> for Setting {
    type Error = String;

    fn try_from(line: String) -> Result<Self, String> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let (name, args) = words.split_first().ok_or("an empty setting")?;
        Self::parse(name, args)
            .ok_or_else(|| format!("no setting `{name}`"))?
            .map_err(|bad| bad.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Setting, String> {
        Setting::try_from(line.to_string())
    }

    /// Each end of every range, and one step outside of it.
    #[test]
    fn a_range_ends_where_it_says() {
        for (name, good, bad, expects) in [
            (
                "default_border pixel",
                ["0", "20"],
                ["-1", "21"],
                "must be 0 to 20",
            ),
            (
                "default_floating_border pixel",
                ["0", "20"],
                ["-1", "21"],
                "must be 0 to 20",
            ),
            (
                "corner_radius",
                ["0", "99"],
                ["-1", "100"],
                "must be 0 to 99",
            ),
            (
                "blur_passes",
                ["0", "10"],
                ["-1", "11"],
                "must be a whole number from 0 to 10",
            ),
            (
                "blur_radius",
                ["0", "10"],
                ["-0.1", "10.1"],
                "must be 0 to 10",
            ),
            ("blur_noise", ["0", "1"], ["-0.1", "1.1"], "must be 0 to 1"),
            (
                "blur_brightness",
                ["0", "2"],
                ["-0.1", "2.1"],
                "must be 0 to 2",
            ),
            (
                "blur_contrast",
                ["0", "2"],
                ["-0.1", "2.1"],
                "must be 0 to 2",
            ),
            (
                "blur_saturation",
                ["0", "2"],
                ["-0.1", "2.1"],
                "must be 0 to 2",
            ),
            (
                "shadow_blur_radius",
                ["0", "99"],
                ["-1", "100"],
                "must be 0 to 99",
            ),
            (
                "shadow_offset",
                ["-99.9 99.9", "99.9 -99.9"],
                ["0 100", "-100 0"],
                "must be two numbers from -99.9 to 99.9",
            ),
            (
                "default_dim_inactive",
                ["0", "1"],
                ["-0.1", "1.1"],
                "must be 0 to 1",
            ),
            (
                "animation_duration_ms",
                ["0", "5000"],
                ["-1", "5001"],
                "must be 0 to 5000",
            ),
            (
                "poise_edge next_window",
                ["200", "10000"],
                ["199", "10001"],
                "must be off, always, or 200 to 10000 ms",
            ),
            (
                "poise_edge corner_shape",
                ["2", "10"],
                ["1.9", "10.1"],
                "must be circle, squircle, or 2 to 10",
            ),
            (
                "poise_edge open_scale",
                ["0.5", "1"],
                ["0.4", "1.1"],
                "must be 0.5 to 1",
            ),
            (
                "poise_edge animation open",
                ["1", "5000"],
                ["0", "5001"],
                "must be off, or 1 to 5000 ms",
            ),
        ] {
            for value in good {
                let line = format!("{name} {value}");
                let setting = parse(&line).unwrap_or_else(|e| panic!("{e}"));
                assert_eq!(parse(&setting.to_string()), Ok(setting), "{line}");
            }
            for value in bad {
                let line = format!("{name} {value}");
                assert_eq!(parse(&line), Err(format!("{line}: {expects}")));
            }
            for junk in ["nan", "inf", "x"] {
                assert!(parse(&format!("{name} {junk}")).is_err(), "{name} {junk}");
            }
        }
    }

    #[test]
    fn every_name_is_read() {
        for name in Setting::NAMES {
            assert!(Setting::parse(name, &[]).is_some(), "{name}");
        }
        assert_eq!(Setting::parse("gaps", &["inner", "3"]), None);
        for key in Setting::EDGE_KEYS {
            let error = parse(&format!("poise_edge {key}")).unwrap_err();
            assert!(!error.contains("is not a setting"), "{error}");
        }
    }

    #[test]
    fn words_and_colours_are_read_and_written_back() {
        for line in [
            "smart_corner_radius on",
            "blur off",
            "blur_xray on",
            "shadows on",
            "shadow_color #11223344",
            "shadow_inactive_color #112233",
            "dim_inactive_colors.unfocused #000000",
            "dim_inactive_colors.urgent #900000",
            "font Sans Medium 10",
            "title_align center",
            "titlebar_padding 12 3",
            "poise_edge lone_ring on",
            "poise_edge next_window off",
            "poise_edge next_window always",
            "poise_edge lines off",
            "poise_edge tone light",
            "poise_edge corner_shape squircle",
            "poise_edge shadows_under all",
            "poise_edge tabs solid",
            "poise_edge animation close off",
            "poise_edge animation move 250",
            "poise_edge animation ring 80",
        ] {
            assert_eq!(parse(line).map(|s| s.to_string()), Ok(line.to_string()));
        }
        assert_eq!(parse("default_border none"), Ok(Setting::BorderWidth(0.0)));
        for (line, border, width) in [
            ("default_floating_border normal", Border::Normal, 2.0),
            ("default_floating_border csd 1", Border::Normal, 1.0),
            ("default_floating_border pixel 3", Border::Pixel, 3.0),
            ("default_floating_border none", Border::None, 0.0),
        ] {
            assert_eq!(parse(line), Ok(Setting::FloatingBorder(border, width)));
        }
        assert_eq!(
            parse("titlebar_padding 5"),
            Ok(Setting::TitlePadding([5.0; 2]))
        );
        for line in [
            "smart_corner_radius maybe",
            "shadow_color red",
            "title_align top",
            "titlebar_padding 1.5",
            "poise_edge tone grey",
            "poise_edge tabs wood",
            "poise_edge shadows_under none",
            "poise_edge lines",
            "poise_edge animation bounce 3",
            "poise_edge sparkle on",
            "poise_edge",
            "gaps inner 3",
        ] {
            assert!(parse(line).is_err(), "{line}");
        }
    }
}
