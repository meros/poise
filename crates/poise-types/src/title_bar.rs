//! Title bars as sway draws them: `titlebar_padding`, `title_align`
//! and the `client.<class>` colours.
//!
//! Plain data, read by a config and drawn by a look. The values and rules are those of sway 1.12
//! (`sway/config.c` `config_defaults`, `sway/commands/client.c`, `sway/tree/container.c`).

use poise_math::Srgba;

/// Where a title sits in its bar (`title_align left|center|right`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TitleAlign {
    #[default]
    Left,
    Center,
    Right,
}

impl TitleAlign {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "left" => Some(Self::Left),
            "center" => Some(Self::Center),
            "right" => Some(Self::Right),
            _ => None,
        }
    }
}

/// The five colours of one `client.<class>` line.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TitleColors {
    /// The frame of the title bar.
    pub border: Srgba,
    /// Inside of that frame, behind the title.
    pub background: Srgba,
    pub text: Srgba,
    /// The edge where a lone child of a split would open the next window.
    pub indicator: Srgba,
    /// The border around the window.
    pub child_border: Srgba,
}

impl TitleColors {
    const fn rgb(hex: u32) -> Srgba {
        Srgba::new(
            ((hex >> 16) & 0xff) as f32 / 255.0,
            ((hex >> 8) & 0xff) as f32 / 255.0,
            (hex & 0xff) as f32 / 255.0,
            1.0,
        )
    }

    const fn sway(border: u32, background: u32, text: u32, indicator: u32, child: u32) -> Self {
        Self {
            border: Self::rgb(border),
            background: Self::rgb(background),
            text: Self::rgb(text),
            indicator: Self::rgb(indicator),
            child_border: Self::rgb(child),
        }
    }
}

/// Which colours a title or a window border takes, in sway's order of precedence
/// (`container_get_current_colors`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleClass {
    Urgent,
    Focused,
    /// Was focused last in its container, while the focus is elsewhere.
    FocusedInactive,
    Unfocused,
}

/// Everything that makes a title bar look as sway's does.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TitleBars {
    /// Space left and right of the title, in logical pixels.
    pub padding_h: f32,
    /// Space above and below the title: the bar is the font's height and twice this.
    pub padding_v: f32,
    pub align: TitleAlign,
    pub focused: TitleColors,
    pub focused_inactive: TitleColors,
    pub unfocused: TitleColors,
    pub urgent: TitleColors,
}

impl Default for TitleBars {
    /// Sway's defaults.
    fn default() -> Self {
        Self {
            padding_h: 5.0,
            padding_v: 4.0,
            align: TitleAlign::Left,
            focused: TitleColors::sway(0x4c_7899, 0x28_5577, 0xff_ffff, 0x2e_9ef4, 0x28_5577),
            focused_inactive: TitleColors::sway(
                0x33_3333, 0x5f_676a, 0xff_ffff, 0x48_4e50, 0x5f_676a,
            ),
            unfocused: TitleColors::sway(0x33_3333, 0x22_2222, 0x88_8888, 0x29_2d2e, 0x22_2222),
            urgent: TitleColors::sway(0x2f_343a, 0x90_0000, 0xff_ffff, 0x90_0000, 0x90_0000),
        }
    }
}

impl TitleBars {
    #[must_use]
    pub const fn colors(&self, class: TitleClass) -> &TitleColors {
        match class {
            TitleClass::Urgent => &self.urgent,
            TitleClass::Focused => &self.focused,
            TitleClass::FocusedInactive => &self.focused_inactive,
            TitleClass::Unfocused => &self.unfocused,
        }
    }

    /// The indicator a `client.<class>` line without a fourth colour gets (`sway/commands/client.c`).
    #[must_use]
    pub const fn default_indicator(class: TitleClass) -> Srgba {
        TitleColors::rgb(match class {
            TitleClass::Focused => 0x2e_9ef4,
            TitleClass::FocusedInactive => 0x48_4e50,
            TitleClass::Unfocused => 0x29_2d2e,
            TitleClass::Urgent => 0x90_0000,
        })
    }

    /// Height of one bar for a font `font_height` pixels high (ascent and descent), as sway's
    /// `container_titlebar_height`.
    #[must_use]
    pub fn bar_height(&self, font_height: f32) -> f32 {
        font_height + 2.0 * self.padding_v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_height_is_font_and_vertical_padding_only() {
        let bars = TitleBars {
            padding_h: 16.0,
            padding_v: 10.0,
            ..TitleBars::default()
        };
        assert_eq!(bars.bar_height(17.0), 37.0);
    }
}
