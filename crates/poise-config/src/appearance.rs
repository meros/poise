//! How windows look, as the config says it: borders, corners, shadows, title bars and motion.

use std::collections::BTreeMap;

use poise_math::{Oklch, SpringConfig};
use poise_types::{
    Border, CornerShape, EdgeSettings, FontDescription, LookKind, MotionKind, MotionTime, Setting,
    TitleBars, WindowDim,
};
use poise_wm::{HideEdgeBorders, SmartBorders, WindowBlur, WindowShadow};
use serde::{Deserialize, Deserializer, Serialize};

/// Which settings a config file sets itself. A look with defaults of its own
/// ([`AppearanceConfig::for_look`]) leaves these alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // One for each setting, read by name.
pub struct Explicit {
    pub border_width: bool,
    pub corner_radius: bool,
    pub corner_exponent: bool,
    pub animation_duration_ms: bool,
    pub open_scale: bool,
    /// `titlebar_padding`: the height of the titles and the room beside them.
    pub title_padding: bool,
    pub title_align: bool,
    /// `shadows` or `shadow.enabled`.
    pub shadows: bool,
    /// The size, the place or the colour of shadows.
    pub shadow_shape: bool,
}

impl Explicit {
    /// What the `[appearance]` table of a TOML config sets.
    pub(super) fn of_toml(appearance: &toml::Table) -> Self {
        let table = |key: &str| appearance.get(key).and_then(toml::Value::as_table);
        let has = |key: &str| appearance.contains_key(key);
        let titles = |key: &str| table("titles").is_some_and(|t| t.contains_key(key));
        let shadow = table("shadow");
        Self {
            border_width: has("border_width"),
            corner_radius: has("corner_radius"),
            corner_exponent: has("corner_exponent"),
            animation_duration_ms: has("animation_duration_ms"),
            open_scale: has("open_scale"),
            title_padding: titles("padding_v") || titles("padding_h"),
            title_align: titles("align"),
            shadows: shadow.is_some_and(|t| t.contains_key("enabled")),
            shadow_shape: shadow.is_some_and(|t| t.keys().any(|k| k != "enabled")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    /// Which look draws the desktop. Chosen at start; `--look` overrides it.
    pub look: LookKind,
    pub border_width: f32,
    /// Optional border width for floating containers (`default_floating_border`);
    /// `None` inherits `border_width`.
    pub floating_border_width: Option<f32>,
    /// `default_floating_border normal|pixel|none`: whether floating windows have a title bar.
    /// Without it they have one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub floating_border: Option<Border>,
    /// Sway `smart_borders on|no_gaps|off`.
    pub smart_borders: SmartBorders,
    /// Sway `hide_edge_borders none|smart|smart_no_gaps`.
    pub hide_edge_borders: HideEdgeBorders,
    pub corner_radius: f32,
    /// SwayFX `smart_corner_radius`: a window that fills the screen has square corners.
    pub smart_corner_radius: bool,
    /// Corner shape: `2.0` is a circular arc, `3.2` the Poise squircle.
    pub corner_exponent: f32,
    /// Hide the tab/stack title bar when a tabbed or stacked container has only a single window
    /// (SwayFX `hide_lone_tab`).
    pub hide_lone_tab: bool,
    pub spring_stiffness: f32,
    pub animate_layout: bool,
    /// Base animation duration in milliseconds for window open/close and crossfade transitions
    /// (matches SwayFX `animation_duration_ms`, default `250.0`).
    pub animation_duration_ms: f32,
    /// Starting/ending scale factor for tiled and floating window open/close animations
    /// (tabbed/stacked windows always fade without scaling; default `0.92`).
    pub open_scale: f32,
    pub focused_border: Oklch,
    pub blur: WindowBlur,
    pub shadow: WindowShadow,
    /// `default_dim_inactive` and its colours.
    pub dim: WindowDim,
    /// `poise_edge { ... }`: what only the edge look has.
    pub edge: EdgeSettings,
    /// Title and tab text font (sway `font pango:<families> [style] <size>`); `None` is the
    /// system's sans-serif. In TOML: `font = "Sans Medium 10"`.
    #[serde(
        serialize_with = "serialize_font_description",
        deserialize_with = "deserialize_font_description",
        skip_serializing_if = "Option::is_none"
    )]
    pub font: Option<FontDescription>,
    /// The `client.*` colours, `titlebar_padding` and `title_align` of a sway config, with sway's
    /// defaults for what it leaves out. `None` keeps the look's own colours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub titles: Option<TitleBars>,
    /// What the config file sets itself.
    #[serde(skip)]
    pub explicit: Explicit,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            look: LookKind::Edge,
            border_width: 2.0,
            floating_border_width: None,
            floating_border: None,
            smart_borders: SmartBorders::Off,
            hide_edge_borders: HideEdgeBorders::None,
            corner_radius: 12.0,
            smart_corner_radius: false,
            corner_exponent: 3.2,
            hide_lone_tab: false,
            spring_stiffness: 420.0,
            animate_layout: true,
            animation_duration_ms: 250.0,
            open_scale: 0.92,
            focused_border: Oklch::new(0.74, 0.14, 235.0, 1.0),
            blur: WindowBlur::default(),
            shadow: WindowShadow::default(),
            dim: WindowDim::default(),
            edge: EdgeSettings::default(),
            font: None,
            titles: None,
            explicit: Explicit::default(),
        }
    }
}

#[allow(clippy::ref_option)] // serde's `serialize_with` hands over `&Option<T>`.
fn serialize_font_description<S>(font: &Option<FontDescription>, s: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match font {
        Some(f) => s.serialize_str(&f.to_pango_string()),
        None => s.serialize_none(),
    }
}

fn deserialize_font_description<'de, D>(d: D) -> Result<Option<FontDescription>, D::Error>
where
    D: Deserializer<'de>,
{
    let s: Option<String> = Option::deserialize(d)?;
    Ok(s.as_deref().and_then(FontDescription::parse))
}

impl AppearanceConfig {
    /// These settings with the defaults of `look` for what the config does not set. `look` is
    /// the one that draws: `--look` and the command `poise_look` win over the file.
    #[must_use]
    pub fn for_look(&self, look: LookKind) -> Self {
        let mut out = self.clone();
        if look != LookKind::Edge {
            return out;
        }
        // What differs from the default was set too, by code instead of a config file.
        let (set, plain) = (self.explicit, Self::default());
        let or = |set: bool, field: &mut f32, plain: f32, value: f32| {
            if !set && *field == plain {
                *field = value;
            }
        };
        or(
            set.border_width,
            &mut out.border_width,
            plain.border_width,
            2.0,
        );
        or(
            set.corner_radius,
            &mut out.corner_radius,
            plain.corner_radius,
            16.0,
        );
        or(
            set.corner_exponent,
            &mut out.corner_exponent,
            plain.corner_exponent,
            2.0,
        );
        or(
            set.animation_duration_ms,
            &mut out.animation_duration_ms,
            plain.animation_duration_ms,
            300.0,
        );
        or(set.open_scale, &mut out.open_scale, plain.open_scale, 0.96);
        if !set.shadows && out.shadow.enabled == plain.shadow.enabled {
            out.shadow.enabled = true;
        }
        if let Some(shape) = self.edge.corner_shape {
            out.corner_exponent = shape.0;
        }
        if let Some(scale) = self.edge.open_scale {
            out.open_scale = scale;
        }
        out
    }

    #[must_use]
    pub fn spring_config(&self) -> SpringConfig {
        SpringConfig::critically_damped(f64::from(self.spring_stiffness))
    }

    /// Whether anything moves at all. `animation_duration_ms 0` beats every other time.
    #[must_use]
    pub fn animates(&self) -> bool {
        self.animate_layout && self.animation_duration_ms > 0.0
    }

    /// How long each kind of motion takes: `animation` in `poise_edge`, else what
    /// `animation_duration_ms` and `spring_stiffness` give.
    #[must_use]
    pub fn motion(&self) -> Motion {
        let set = self.edge.animation;
        let or = |time: Option<MotionTime>, other: f32| time.map_or(other, |t| t.0);
        Motion {
            open_ms: or(set.open, self.animation_duration_ms),
            close_ms: or(set.close, self.animation_duration_ms * 2.0 / 3.0),
            ring_ms: or(set.ring, 150.0),
            spring: match set.moving {
                None => Some(self.spring_config()),
                Some(MotionTime(ms)) => {
                    (ms > 0.0).then(|| SpringConfig::critically_damped_in(f64::from(ms)))
                }
            },
        }
    }

    /// The title bars, with the look's own colours when the config has none.
    fn titles_mut(&mut self) -> &mut TitleBars {
        let ring = self.focused_border;
        self.titles.get_or_insert_with(|| {
            let mut titles = TitleBars::default();
            let ring = ring.to_linear_rgba().to_srgba();
            titles.focused.child_border = ring;
            titles.focused.indicator = ring;
            titles
        })
    }

    /// Take over one setting, of a config line or a command.
    pub fn set(&mut self, setting: &Setting) {
        match setting {
            Setting::BorderWidth(w) => {
                self.border_width = *w;
                self.explicit.border_width = true;
            }
            Setting::FloatingBorder(border, w) => {
                self.floating_border = Some(*border);
                self.floating_border_width = Some(*w);
            }
            Setting::CornerRadius(r) => {
                self.corner_radius = *r;
                self.explicit.corner_radius = true;
            }
            Setting::SmartCornerRadius(on) => self.smart_corner_radius = *on,
            Setting::Blur(on) => self.blur.enabled = *on,
            Setting::BlurXray(on) => self.blur.xray = *on,
            Setting::BlurPasses(n) => self.blur.passes = *n,
            Setting::BlurRadius(v) => self.blur.radius = *v,
            Setting::BlurNoise(v) => self.blur.noise = *v,
            Setting::BlurBrightness(v) => self.blur.brightness = *v,
            Setting::BlurContrast(v) => self.blur.contrast = *v,
            Setting::BlurSaturation(v) => self.blur.saturation = *v,
            Setting::Shadows(on) => {
                self.shadow.enabled = *on;
                self.explicit.shadows = true;
            }
            Setting::ShadowBlurRadius(v) => {
                self.shadow.blur_radius = *v;
                self.explicit.shadow_shape = true;
            }
            Setting::ShadowOffset(offset) => {
                self.shadow.offset = *offset;
                self.explicit.shadow_shape = true;
            }
            Setting::ShadowColor(color) => {
                self.shadow.color = *color;
                self.explicit.shadow_shape = true;
            }
            Setting::ShadowInactiveColor(color) => {
                self.shadow.inactive_color = Some(*color);
                self.explicit.shadow_shape = true;
            }
            Setting::DimInactive(amount) => self.dim.amount = *amount,
            Setting::DimColor(color) => self.dim.unfocused = *color,
            Setting::DimUrgentColor(color) => self.dim.urgent = *color,
            Setting::Font(font) => self.font = Some(font.clone()),
            Setting::TitleAlign(align) => {
                self.titles_mut().align = *align;
                self.explicit.title_align = true;
            }
            Setting::TitlePadding([h, v]) => {
                let titles = self.titles_mut();
                (titles.padding_h, titles.padding_v) = (*h, *v);
                self.explicit.title_padding = true;
            }
            Setting::AnimationDuration(ms) => {
                self.animation_duration_ms = *ms;
                self.explicit.animation_duration_ms = true;
            }
            Setting::LoneRing(on) => self.edge.lone_ring = *on,
            Setting::NextWindow(next) => self.edge.next_window = *next,
            Setting::Lines(on) => self.edge.lines = *on,
            Setting::Tone(tone) => self.edge.tone = *tone,
            Setting::CornerShape(shape) => self.edge.corner_shape = Some(*shape),
            Setting::ShadowsUnder(under) => self.edge.shadows_under = *under,
            Setting::Tabs(tabs) => self.edge.tabs = *tabs,
            Setting::OpenScale(scale) => self.edge.open_scale = Some(*scale),
            Setting::Animation(kind, time) => {
                let set = &mut self.edge.animation;
                *match kind {
                    MotionKind::Open => &mut set.open,
                    MotionKind::Close => &mut set.close,
                    MotionKind::Move => &mut set.moving,
                    MotionKind::Ring => &mut set.ring,
                } = Some(*time);
            }
        }
    }

    /// What each setting is with `look`, by its name, for the text of a warning.
    #[must_use]
    pub fn settings_now(&self, look: LookKind) -> BTreeMap<String, String> {
        let a = self.for_look(look);
        let titles = a.titles.unwrap_or_default();
        let motion = a.motion();
        let time = |kind, ms| Setting::Animation(kind, MotionTime(ms));
        let mut now: BTreeMap<String, String> = [
            Setting::BorderWidth(a.border_width),
            Setting::FloatingBorder(
                a.floating_border.unwrap_or(Border::Normal),
                a.floating_border_width.unwrap_or(a.border_width),
            ),
            Setting::CornerRadius(a.corner_radius),
            Setting::SmartCornerRadius(a.smart_corner_radius),
            Setting::Blur(a.blur.enabled),
            Setting::BlurXray(a.blur.xray),
            Setting::BlurPasses(a.blur.passes),
            Setting::BlurRadius(a.blur.radius),
            Setting::BlurNoise(a.blur.noise),
            Setting::BlurBrightness(a.blur.brightness),
            Setting::BlurContrast(a.blur.contrast),
            Setting::BlurSaturation(a.blur.saturation),
            Setting::Shadows(a.shadow.enabled),
            Setting::ShadowBlurRadius(a.shadow.blur_radius),
            Setting::ShadowOffset(a.shadow.offset),
            Setting::ShadowColor(a.shadow.color),
            Setting::ShadowInactiveColor(a.shadow.color_for(false)),
            Setting::DimInactive(a.dim.amount),
            Setting::DimColor(a.dim.unfocused),
            Setting::DimUrgentColor(a.dim.urgent),
            Setting::TitleAlign(titles.align),
            Setting::TitlePadding([titles.padding_h, titles.padding_v]),
            Setting::AnimationDuration(a.animation_duration_ms),
            Setting::LoneRing(a.edge.lone_ring),
            Setting::NextWindow(a.edge.next_window),
            Setting::Lines(a.edge.lines),
            Setting::Tone(a.edge.tone),
            Setting::CornerShape(CornerShape(a.corner_exponent)),
            Setting::ShadowsUnder(a.edge.shadows_under),
            Setting::Tabs(a.edge.tabs),
            Setting::OpenScale(a.open_scale),
            time(MotionKind::Open, motion.open_ms),
            time(MotionKind::Close, motion.close_ms),
            time(MotionKind::Ring, motion.ring_ms),
        ]
        .iter()
        .map(|setting| (setting.name().to_string(), setting.value()))
        .collect();
        let font = a.font.map(|f| f.to_pango_string());
        now.insert(
            "font".to_string(),
            font.unwrap_or_else(|| "the system's font".to_string()),
        );
        let moving = a.edge.animation.moving;
        now.insert(
            "poise_edge animation move".to_string(),
            moving.map_or("the usual spring".to_string(), |t| t.to_string()),
        );
        now
    }
}

/// How long the edge look takes for each kind of motion; 0 is at once.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion {
    pub open_ms: f32,
    pub close_ms: f32,
    /// A ring or a line that changes.
    pub ring_ms: f32,
    /// Moves and resizes; `None` is at once.
    pub spring: Option<SpringConfig>,
}
