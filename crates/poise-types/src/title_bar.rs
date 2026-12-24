//! Title bars as sway draws them: `titlebar_padding`, `titlebar_border_thickness`, `title_align`
//! and the `client.<class>` colours.
//!
//! Plain data, read by a config and drawn by a look. The values and rules are those of sway 1.12
//! (`sway/config.c` `config_defaults`, `sway/commands/client.c`, `sway/tree/container.c`).

use poise_math::Srgba;

use crate::glass::parse_hex_rgba;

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
    /// The frame of the title bar, `titlebar_border_thickness` wide.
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

    /// The colours after `client.<class>`: `<border> <background> <text> [<indicator>
    /// [<child_border>]]`, as `sway/commands/client.c` reads them. The indicator defaults per
    /// class, the child border to the background.
    ///
    /// # Errors
    ///
    /// What is wrong with them, for the user.
    pub fn parse(class: TitleClass, colors: &[impl AsRef<str>]) -> Result<Self, String> {
        if !(3..=5).contains(&colors.len()) {
            return Err(format!(
                "expected 3 to 5 colours (border background text [indicator [child_border]]), got {}",
                colors.len()
            ));
        }
        let parsed: Vec<Srgba> = colors
            .iter()
            .map(|c| {
                let c = c.as_ref();
                parse_hex_rgba(c).ok_or_else(|| format!("`{c}` is not a #rrggbb[aa] colour"))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            border: parsed[0],
            background: parsed[1],
            text: parsed[2],
            indicator: parsed
                .get(3)
                .copied()
                .unwrap_or_else(|| TitleBars::default_indicator(class)),
            child_border: parsed.get(4).copied().unwrap_or(parsed[1]),
        })
    }
}

/// Which colours a title or a window border takes, in sway's order of precedence
/// (`container_get_current_colors`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleClass {
    Urgent,
    Focused,
    /// Was focused last in its container, while the focus is elsewhere.
    FocusedInactive,
    Unfocused,
}

impl TitleClass {
    /// The class that a `client.<class>` directive names.
    #[must_use]
    pub fn from_directive(directive: &str) -> Option<Self> {
        match directive {
            "client.focused" => Some(Self::Focused),
            "client.focused_inactive" => Some(Self::FocusedInactive),
            "client.unfocused" => Some(Self::Unfocused),
            "client.urgent" => Some(Self::Urgent),
            _ => None,
        }
    }

    /// Urgent comes first, then focused, then the container's last focused child.
    #[must_use]
    pub const fn of(urgent: bool, focused: bool, focused_inactive: bool) -> Self {
        if urgent {
            Self::Urgent
        } else if focused {
            Self::Focused
        } else if focused_inactive {
            Self::FocusedInactive
        } else {
            Self::Unfocused
        }
    }
}

/// Everything that makes a title bar look as sway's does.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TitleBars {
    /// Space left and right of the title, in logical pixels.
    pub padding_h: f32,
    /// Space above and below the title: the bar is the font's height and twice this.
    pub padding_v: f32,
    /// Width of the frame inside the bar, which takes no extra height.
    pub border_thickness: f32,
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
            border_thickness: 1.0,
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

    pub const fn colors_mut(&mut self, class: TitleClass) -> &mut TitleColors {
        match class {
            TitleClass::Urgent => &mut self.urgent,
            TitleClass::Focused => &mut self.focused,
            TitleClass::FocusedInactive => &mut self.focused_inactive,
            TitleClass::Unfocused => &mut self.unfocused,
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

    /// Left edge of a title `text_w` wide in a bar `bar_w` wide, from the bar's left edge, and
    /// the width it may take; as sway's `container_arrange_title_bar` without marks.
    #[must_use]
    pub fn title_place(&self, bar_w: f32, text_w: f32) -> (f32, f32) {
        let pad = self.padding_h;
        let x = match self.align {
            TitleAlign::Left => pad,
            TitleAlign::Center => ((bar_w - text_w) / 2.0).floor(),
            TitleAlign::Right => bar_w - pad - text_w,
        }
        .max(pad);
        let width = text_w.min(bar_w - x - pad).max(0.0);
        (x, width)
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
            border_thickness: 1.0,
            ..TitleBars::default()
        };
        assert_eq!(bars.bar_height(17.0), 37.0);
    }

    #[test]
    fn titles_are_placed_as_sway_places_them() {
        let mut bars = TitleBars {
            padding_h: 16.0,
            ..TitleBars::default()
        };
        assert_eq!(bars.title_place(200.0, 50.0), (16.0, 50.0));
        bars.align = TitleAlign::Center;
        assert_eq!(bars.title_place(200.0, 51.0), (74.0, 51.0));
        bars.align = TitleAlign::Right;
        assert_eq!(bars.title_place(200.0, 50.0), (134.0, 50.0));
        // Too wide: it starts at the padding and is cut at the padding on the other side.
        for align in [TitleAlign::Left, TitleAlign::Center, TitleAlign::Right] {
            bars.align = align;
            assert_eq!(bars.title_place(100.0, 300.0), (16.0, 68.0));
        }
    }

    #[test]
    fn urgent_wins_then_focus_then_focused_inactive() {
        assert_eq!(TitleClass::of(true, true, true), TitleClass::Urgent);
        assert_eq!(TitleClass::of(false, true, true), TitleClass::Focused);
        assert_eq!(
            TitleClass::of(false, false, true),
            TitleClass::FocusedInactive
        );
        assert_eq!(TitleClass::of(false, false, false), TitleClass::Unfocused);
    }
}
