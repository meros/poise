//! What a setting changes in the config, and the settings that count: those of the file with what
//! commands set over them.

use std::collections::BTreeMap;

use poise_types::{Border, CornerShape, MotionKind, MotionTime, Setting};
use poise_wm::Overrides;

use crate::{PoiseConfig, WallpaperConfig};

impl PoiseConfig {
    /// The settings that count: these of the file, and what commands set since over them. The
    /// layers that commands made private are not in it: the WM keeps the config's apart, which no
    /// command changes.
    #[must_use]
    pub fn with(&self, commands: &Overrides) -> Self {
        let mut out = self.clone();
        // Named one by one, so that a new kind of command cannot be forgotten here.
        let Overrides {
            wallpaper,
            inner_gap,
            outer_gap,
            side_gaps,
            workspace_gaps,
            settings,
            hide_cursor,
            input,
            look,
            title_colors,
            parts,
            window_rules,
            private_layers: _,
            layer_effects,
        } = commands;
        if let Some((source, mode)) = wallpaper {
            out.wallpaper = WallpaperConfig {
                path: Some(source.into()),
                mode: mode.clone(),
            };
        }
        let layout = &mut out.layout;
        layout.inner_gap = inner_gap.unwrap_or(layout.inner_gap);
        layout.outer_gap = outer_gap.unwrap_or(layout.outer_gap);
        layout.side_gaps = side_gaps.unwrap_or(layout.side_gaps);
        for (name, own) in workspace_gaps {
            let below = out.workspace_gaps.entry(name.clone()).or_default();
            *below = own.over(below);
        }
        for setting in settings {
            out.set(setting);
        }
        out.appearance.look = look.unwrap_or(out.appearance.look);
        for (class, colors) in title_colors {
            *out.appearance.titles_mut().colors_mut(*class) = *colors;
        }
        out.appearance.parts.extend(parts);
        for rule in window_rules {
            if !out.window_rules.contains(rule) {
                out.window_rules.push(rule.clone());
            }
        }
        out.input.hide_cursor = out.input.hide_cursor.with(*hide_cursor);
        out.input.commands.clone_from(input);
        out.layer_effects.extend(layer_effects.clone());
        out
    }

    /// Take over one setting, of a config line or a command.
    pub fn set(&mut self, setting: &Setting) {
        let look = &mut self.appearance;
        match setting {
            Setting::FloatingSnap(on) => self.layout.floating_snap = *on,
            Setting::HideLoneTab(on) => look.hide_lone_tab = *on,
            Setting::BorderWidth(w) => {
                look.border_width = *w;
                look.explicit.border_width = true;
            }
            Setting::FloatingBorder(border, w) => {
                look.floating_border = Some(*border);
                look.floating_border_width = Some(*w);
            }
            Setting::CornerRadius(r) => {
                look.corner_radius = *r;
                look.explicit.corner_radius = true;
            }
            Setting::SmartCornerRadius(on) => look.smart_corner_radius = *on,
            Setting::Blur(on) => look.blur.enabled = *on,
            Setting::BlurXray(on) => look.blur.xray = *on,
            Setting::BlurPasses(n) => look.blur.passes = *n,
            Setting::BlurRadius(v) => look.blur.radius = *v,
            Setting::BlurNoise(v) => look.blur.noise = *v,
            Setting::BlurBrightness(v) => look.blur.brightness = *v,
            Setting::BlurContrast(v) => look.blur.contrast = *v,
            Setting::BlurSaturation(v) => look.blur.saturation = *v,
            Setting::Shadows(on) => {
                look.shadow.enabled = *on;
                look.explicit.shadows = true;
            }
            Setting::ShadowBlurRadius(v) => {
                look.shadow.blur_radius = *v;
                look.explicit.shadow_shape = true;
            }
            Setting::ShadowOffset(offset) => {
                look.shadow.offset = *offset;
                look.explicit.shadow_shape = true;
            }
            Setting::ShadowColor(color) => {
                look.shadow.color = *color;
                look.explicit.shadow_shape = true;
            }
            Setting::ShadowInactiveColor(color) => {
                look.shadow.inactive_color = Some(*color);
                look.explicit.shadow_shape = true;
            }
            Setting::DimInactive(amount) => look.dim.amount = *amount,
            Setting::DimColor(color) => look.dim.unfocused = *color,
            Setting::DimUrgentColor(color) => look.dim.urgent = *color,
            Setting::Font(font) => look.font = Some(font.clone()),
            Setting::TitleAlign(align) => {
                look.titles_mut().align = *align;
                look.explicit.title_align = true;
            }
            Setting::TitlePadding([h, v]) => {
                let titles = look.titles_mut();
                (titles.padding_h, titles.padding_v) = (*h, *v);
                look.explicit.title_padding = true;
            }
            Setting::AnimationDuration(ms) => {
                look.animation_duration_ms = *ms;
                look.explicit.animation_duration_ms = true;
            }
            Setting::ReducedMotion(on) => look.reduced_motion = *on,
            Setting::LoneRing(on) => look.edge.lone_ring = *on,
            Setting::NextWindow(next) => look.edge.next_window = *next,
            Setting::Lines(on) => look.edge.lines = *on,
            Setting::Tone(tone) => look.edge.tone = *tone,
            Setting::CornerShape(shape) => look.edge.corner_shape = Some(*shape),
            Setting::ShadowsUnder(under) => look.edge.shadows_under = *under,
            Setting::Tabs(tabs) => look.edge.tabs = *tabs,
            Setting::PinSize(size) => self.pins.size = *size,
            Setting::PinCorner(corner) => self.pins.corner = *corner,
            Setting::OpenScale(scale) => look.edge.open_scale = Some(*scale),
            Setting::Animation(kind, time) => {
                let set = &mut look.edge.animation;
                *match kind {
                    MotionKind::Open => &mut set.open,
                    MotionKind::Close => &mut set.close,
                    MotionKind::Move => &mut set.moving,
                    MotionKind::Ring => &mut set.ring,
                } = Some(*time);
            }
        }
    }

    /// What each setting is, by its name, for the text of a warning.
    #[must_use]
    pub fn settings_now(&self) -> BTreeMap<String, String> {
        let a = self.appearance.for_look(self.appearance.look);
        let titles = a.titles.unwrap_or_default();
        let motion = a.motion();
        let time = |kind, ms| Setting::Animation(kind, MotionTime(ms));
        let mut now: BTreeMap<String, String> = [
            Setting::BorderWidth(a.border_width),
            Setting::FloatingBorder(
                a.floating_border.unwrap_or(Border::Normal),
                a.floating_border_width.unwrap_or(a.border_width),
            ),
            Setting::FloatingSnap(self.layout.floating_snap),
            Setting::HideLoneTab(a.hide_lone_tab),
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
            Setting::ReducedMotion(a.reduced_motion),
            Setting::LoneRing(a.edge.lone_ring),
            Setting::NextWindow(a.edge.next_window),
            Setting::Lines(a.edge.lines),
            Setting::Tone(a.edge.tone),
            Setting::CornerShape(CornerShape(a.corner_exponent)),
            Setting::ShadowsUnder(a.edge.shadows_under),
            Setting::Tabs(a.edge.tabs),
            Setting::OpenScale(a.open_scale),
            Setting::PinSize(self.pins.size),
            Setting::PinCorner(self.pins.corner),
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
        now.insert("gaps inner".to_string(), self.layout.inner_gap.to_string());
        now.insert("gaps outer".to_string(), self.layout.outer_gap.to_string());
        now.insert(
            "poise_edge animation move".to_string(),
            moving.map_or("the usual spring".to_string(), |t| t.to_string()),
        );
        now
    }
}
